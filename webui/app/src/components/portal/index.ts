/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal Dashboard Components
 *
 * This module exports all components for the tenant self-service portal.
 * These components are designed for tenant users to manage their own resources,
 * distinct from the admin dashboard which has cross-tenant visibility.
 */

export { PortalDashboard, type PortalDashboardProps } from './PortalDashboard';
export {
  AccountLimitsDashboard,
  type AccountLimitsDashboardProps,
  type LiveMode,
} from './AccountLimitsDashboard';
export { CredentialsManager, type CredentialsManagerProps } from './CredentialsManager';
export {
  ConfigureCredentialsWizard,
  type ConfigureCredentialsWizardProps,
} from './ConfigureCredentialsWizard';
export { PortalApiKeyManager, type PortalApiKeyManagerProps } from './PortalApiKeyManager';
export { PortalUsageChart, type PortalUsageChartProps } from './PortalUsageChart';
export { PortalDocs, type PortalDocsProps } from './PortalDocs';
export { SupportTicketForm, type SupportTicketFormProps } from './SupportTicketForm';
