/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Portal API Keys page.
 *
 * Renders the real PortalApiKeyManager component within the portal layout.
 * The component gracefully handles missing API data by showing error/empty states.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { PortalPageLayout } from './portal-admin-layouts';
import { PortalApiKeyManager } from '../components/portal';
import type { PortalApiKeyListResponse } from '../services/portal/types';

// =============================================================================
// Mock data (prevents real API calls in Storybook)
// =============================================================================

const mockApiKeysData: PortalApiKeyListResponse = {
  keys: [
    {
      id: 'key-001',
      description: 'Production API',
      key_prefix: 'ah_prod_',
      is_active: true,
      created_at: '2026-01-10T08:00:00Z',
      last_used_at: '2026-01-26T09:30:00Z',
    },
    {
      id: 'key-002',
      description: 'CI/CD Pipeline',
      key_prefix: 'ah_ci_pi',
      is_active: true,
      expires_at: '2026-06-01T00:00:00Z',
      created_at: '2025-12-20T14:00:00Z',
      last_used_at: '2026-01-25T18:00:00Z',
    },
    {
      id: 'key-003',
      description: 'Development (old)',
      key_prefix: 'ah_dev_o',
      is_active: false,
      created_at: '2025-09-01T10:00:00Z',
    },
  ],
  total: 3,
};

// =============================================================================
// Storybook configuration
// =============================================================================

export default {
  title: 'Pages/Portal API Keys',
  component: PortalApiKeyManager,
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof PortalApiKeyManager>;

type Story = StoryObj<typeof PortalApiKeyManager>;

// =============================================================================
// Stories
// =============================================================================

/** API keys list page within the portal layout. */
export const Default: Story = {
  render: () => (
    <PortalPageLayout activeNav="API Keys">
      <div class="space-y-6">
        <div>
          <h1 class="text-2xl font-bold text-heading">API Keys</h1>
          <p class="mt-1 text-sm text-secondary">
            Manage your API keys for programmatic access to Agent Harbor.
          </p>
        </div>
        <PortalApiKeyManager initialData={mockApiKeysData} />
      </div>
    </PortalPageLayout>
  ),
};
