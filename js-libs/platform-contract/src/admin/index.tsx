/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Open-source fallback for the commercial Admin pages (M12).
 *
 * The hosted admin panel (customer/revenue/fleet management) is a commercial
 * feature served by a SEPARATE deployable artifact + origin (see
 * platform/specs/Platform-Commercial.md → "Admin plane"). The open dashboard's
 * thin `/admin/*` route shells render the real pages ONLY when the platform
 * `billing`/`managedExecutors` capabilities are enabled (`PlatformOnly`); in
 * local/OSS mode the shell shows the UpgradeCTA and these components are never
 * mounted. They exist purely to keep the `@agent-harbor/platform-contract/admin`
 * import seam resolvable when the private `platform/` submodule is absent (so the
 * dashboard builds in the ABSENT matrix configuration).
 *
 * They are genuine, non-throwing components: if one ever did render it shows a
 * clear "available on Agent Harbor Cloud" notice rather than crashing. When the
 * submodule IS present, the bundler aliases this subpath to the real
 * implementations in `platform/src/admin/`.
 */

import type { JSX } from 'solid-js';
import type {
  AdminCustomer,
  AdminCustomerDetail,
  AdminExecutorFleetItem,
  BreakageGroupDetail,
  BreakageGroupList,
  BreakageGroupPatch,
  BreakageGroupQuery,
  BreakageGroupSummary,
  BreakageNote,
  RevenueMetrics,
} from '@agent-harbor/rest-client';

/** The minimal admin rest-client surface (mirrors the commercial `AdminApi`). */
export interface AdminApi {
  listAdminCustomers(params?: { plan?: string; search?: string }): Promise<AdminCustomer[]>;
  getAdminCustomerDetail(orgId: string): Promise<AdminCustomerDetail>;
  listAdminExecutorFleet(): Promise<AdminExecutorFleetItem[]>;
  getRevenueMetrics(): Promise<RevenueMetrics>;
}

export interface CustomersPageProps {
  api: AdminApi;
}
export interface CustomerDetailPageProps {
  api: AdminApi;
  orgId: string;
}
export interface FleetPageProps {
  api: AdminApi;
}
export interface RevenuePageProps {
  api: AdminApi;
}

/** What the operator may do on the breakage triage routes (mirrors the commercial type). */
export interface BreakageOperatorCapabilities {
  read: boolean;
  triage: boolean;
  mfa: boolean;
}

/** Options of a triage write (mirrors the commercial type). */
export interface BreakageWriteOptions {
  idempotencyKey: string;
}

/** A refused triage request (mirrors the commercial type). */
export interface BreakageApiFailure {
  status: number;
  reason: string;
  pointer?: string;
}

/** The breakage triage client slice (mirrors the commercial `BreakageTriageApi`). */
export interface BreakageTriageApi {
  listBreakageGroups(query: BreakageGroupQuery): Promise<BreakageGroupList>;
  getBreakageGroup(groupId: string): Promise<BreakageGroupDetail>;
  updateBreakageGroup(
    groupId: string,
    patch: BreakageGroupPatch,
    options: BreakageWriteOptions,
  ): Promise<BreakageGroupSummary>;
  addBreakageNote(
    groupId: string,
    body: string,
    options: BreakageWriteOptions,
  ): Promise<BreakageNote>;
  breakageOperatorCapabilities(): BreakageOperatorCapabilities;
}

/** The whole admin-plane client (mirrors the commercial type). */
export interface AdminPlaneApi extends AdminApi, BreakageTriageApi {}

export interface BreakageGroupsPageProps {
  api: BreakageTriageApi;
  basePath?: string;
}
export interface BreakageGroupDetailPageProps {
  api: BreakageTriageApi;
  groupId: string;
  basePath?: string;
}

function CloudNotice(props: { title: string }): JSX.Element {
  return (
    <div class="flex min-h-[60vh] items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">{props.title} is available on Agent Harbor Cloud.</p>
      </div>
    </div>
  );
}

export function CustomersPage(_props: CustomersPageProps): JSX.Element {
  return <CloudNotice title="Customer management" />;
}

export function CustomerDetailPage(_props: CustomerDetailPageProps): JSX.Element {
  return <CloudNotice title="Customer details" />;
}

export function FleetPage(_props: FleetPageProps): JSX.Element {
  return <CloudNotice title="The executor fleet view" />;
}

export function RevenuePage(_props: RevenuePageProps): JSX.Element {
  return <CloudNotice title="The revenue dashboard" />;
}

export function BreakageGroupsPage(_props: BreakageGroupsPageProps): JSX.Element {
  return <CloudNotice title="Breakage triage" />;
}

export function BreakageGroupDetailPage(_props: BreakageGroupDetailPageProps): JSX.Element {
  return <CloudNotice title="Breakage triage" />;
}
