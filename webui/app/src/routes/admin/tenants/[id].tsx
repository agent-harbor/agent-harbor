/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Tenant Layout
 *
 * Layout wrapper for all tenant sub-pages.
 * Renders children (nested routes) for /admin/tenants/:id/*.
 */

import { RouteSectionProps } from '@solidjs/router';

export default function TenantLayout(props: RouteSectionProps) {
  return <>{props.children}</>;
}
