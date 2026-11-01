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
        <div class="space-y-6">
          <div>
            <h1 class="text-2xl font-bold text-heading">API Keys</h1>
            <p class="mt-1 text-sm text-secondary">
              Manage your API keys for programmatic access to Agent Harbor.
            </p>
          </div>
          <PortalApiKeyManager />
        </div>
      </>
    </HostedOnlyRoute>
  );
}
