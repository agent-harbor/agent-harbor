/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Read-Only Viewer route (Session-Sharing M4) for `/shared/<session_id>`.
 * The route reads the link (the session id, and the owner name and share
 * scope its query string carries) and supplies the page's services; the page
 * is pages/shared-session/SharedSessionPageView.
 */

import { useParams, useSearchParams } from '@solidjs/router';
import { Meta, Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { SharedSessionPageView } from '~/pages/shared-session/SharedSessionPageView';
import { createSharedSessionPageVM } from '~/pages/shared-session/shared-session-page-vm';
import { useSharedSessionPageServices } from '~/pages/shared-session/services-context';

export default function SharedSession() {
  const params = useParams();
  const [search] = useSearchParams();
  const text = (value: string | string[] | undefined) =>
    typeof value === 'string' ? value : undefined;
  const vm = createSharedSessionPageVM(useSharedSessionPageServices(), {
    sessionId: () => params['id'] ?? '',
    ownerName: () => text(search['owner']),
    shareScope: () => text(search['scope']),
  });

  return (
    <>
      <Title>{format(t`Agent Harbor — Shared Session`)}</Title>
      <Meta
        name="description"
        content={format(t`A read-only view of a shared Agent Harbor session — live or completed.`)}
      />
      <SharedSessionPageView vm={vm} />
    </>
  );
}
