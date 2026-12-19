/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal API Keys Page
 *
 * Self-service API key management for the current tenant.
 * Allows tenants to create, view, and revoke their own API keys.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { PortalApiKeysPageView } from '../../pages/portal/PortalApiKeysPageView';

export default function PortalApiKeysPage() {
  return (
    <>
      <Title>{format(t`API Keys - Agent Harbor Portal`)}</Title>
      <PortalApiKeysPageView />
    </>
  );
}
