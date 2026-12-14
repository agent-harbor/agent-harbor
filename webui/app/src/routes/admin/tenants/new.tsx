/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Create Tenant Page
 *
 * Form for creating a new tenant with validation.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useNavigate } from '@solidjs/router';

import { CreateTenantPageView } from '~/pages/admin/CreateTenantPageView';
import { createCreateTenantPageVM } from '~/pages/admin/create-tenant-page-vm';
import { useAdminApi } from '~/services/admin/context';

export default function CreateTenantPage() {
  const navigate = useNavigate();
  const vm = createCreateTenantPageVM(useAdminApi(), { navigate: path => navigate(path) });
  return (
    <>
      <Title>{format(t`Create Tenant - Agent Harbor Admin`)}</Title>
      <CreateTenantPageView vm={vm} />
    </>
  );
}
