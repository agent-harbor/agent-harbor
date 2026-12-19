/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant Detail Page
 *
 * Displays comprehensive tenant information including:
 * - Basic tenant details (name, slug, status)
 * - Quick links to quotas, API keys, and usage
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useParams } from '@solidjs/router';

import { TenantDetailPageView } from '~/pages/admin/TenantDetailPageView';

export default function TenantDetailPage() {
  const params = useParams<{ id: string }>();
  return (
    <>
      <Title>{format(t`Tenant Details - Agent Harbor Admin`)}</Title>
      <TenantDetailPageView tenantId={params.id} />
    </>
  );
}
