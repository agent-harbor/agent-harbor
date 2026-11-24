/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin audit-log page: the viewer, which carries the page's one heading
 * beside its Export action and reads the admin API (`useAdminApi`).
 */

import type { JSX } from 'solid-js';

import { AuditLogViewer } from '../../components/admin';

export function AuditLogsPageView(): JSX.Element {
  return <AuditLogViewer />;
}
