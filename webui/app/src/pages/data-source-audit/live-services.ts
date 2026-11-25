/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The data-source audit page's live services: `GET /api/v1/audit/data-sources`
 * with the WebUI's session cookie.
 */

import { fetchDataSourceAudit } from '../../lib/data-access';
import type { DataSourceAuditPageServices } from './services';

export function createLiveDataSourceAuditPageServices(): DataSourceAuditPageServices {
  return { readAudit: () => fetchDataSourceAudit() };
}
