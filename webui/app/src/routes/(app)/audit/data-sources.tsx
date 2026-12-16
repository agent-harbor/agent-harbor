/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The data-source audit view (SDS6): recent history reads, step-ups and
 * step-up factor changes from the daemon's hash-chained audit log
 * (`GET /api/v1/audit/data-sources`, the same listing as
 * `ah audit data-sources`). The page shows ids, counts and grants, never
 * content. The route supplies the page's services; the page is
 * pages/data-source-audit/DataSourceAuditPageView.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import type { JSX } from 'solid-js';

import { DataSourceAuditPageView } from '~/pages/data-source-audit/DataSourceAuditPageView';
import { createDataSourceAuditPageVM } from '~/pages/data-source-audit/data-source-audit-page-vm';
import { useDataSourceAuditPageServices } from '~/pages/data-source-audit/services-context';

export default function DataSourceAuditPage(): JSX.Element {
  const vm = createDataSourceAuditPageVM(useDataSourceAuditPageServices());
  return (
    <>
      <Title>{format(t`Data-source audit - Agent Harbor`)}</Title>
      <DataSourceAuditPageView vm={vm} />
    </>
  );
}
