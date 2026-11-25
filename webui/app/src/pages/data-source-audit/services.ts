/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the data-source audit page (`/audit/data-sources`, SDS6) is given
 * (WTA-AREQ4): the audit listing read. A story or test supplies a stand-in.
 */

import type { DataSourceAuditListing } from '../../lib/data-access';

export interface DataSourceAuditPageServices {
  /** The listing with its chain verified; `null` when it cannot be read. */
  readAudit: () => Promise<DataSourceAuditListing | null>;
}
