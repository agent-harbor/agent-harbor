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
import { PortalApiKeyManager } from '~/components/portal';
import { HostedOnlyRoute } from '~/components/platform/HostedOnlyRoute';

export default function PortalApiKeysPage() {
  return (
    <HostedOnlyRoute areaLabel="API key management">
      <>
        <Title>API Keys - Agent Harbor Portal</Title>
        {/* The manager carries the page's one heading, beside Create Key. */}
        <PortalApiKeyManager />
      </>
    </HostedOnlyRoute>
  );
}
