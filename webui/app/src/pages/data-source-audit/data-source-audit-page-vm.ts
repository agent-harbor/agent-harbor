/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The data-source audit page's ViewModel (SDS6, WTA-AREQ4): the listing,
 * read in the browser only (it needs the WebUI's session cookie), and each
 * record's row as the page shows it: ids, counts and grants, never content.
 */

import { createResource, createSignal, onMount, type Accessor } from 'solid-js';

import {
  auditPrincipalLabel,
  type DataSourceAuditListing,
  type DataSourceAuditRecord,
} from '../../lib/data-access';
import type { DataSourceAuditPageServices } from './services';

export interface DataSourceAuditRow {
  time: string;
  event: string;
  decision: string;
  who: string;
  what: string;
  details: string;
}

/** One record as its table row shows it. */
export function auditRow(record: DataSourceAuditRecord): DataSourceAuditRow {
  const detail = record.detail;
  return {
    time: record.decidedAt,
    event: record.verb,
    decision: `${record.decision} (${record.reason})`,
    who: auditPrincipalLabel(record),
    what: record.resource ?? '-',
    details:
      record.verb === 'data-source.read'
        ? `${detail?.itemCount ?? 0} items, ${detail?.bytes ?? 0} bytes, ${
            detail?.maskingLifted ? 'unmasked' : `${detail?.masked ?? 0} masked`
          }`
        : (detail?.method ?? ''),
  };
}

/** The chain's state as the page states it. */
export function chainLine(listing: DataSourceAuditListing): string {
  return listing.chain?.verified
    ? 'Audit chain: verified.'
    : `Audit chain: BROKEN (${listing.chain?.brokenAt ?? 'unknown link'}).`;
}

export interface DataSourceAuditPageVM {
  /** True once the read has answered (a listing or `null`). */
  settled: Accessor<boolean>;
  /** The listing; `null` when the log cannot be read. */
  listing: Accessor<DataSourceAuditListing | null | undefined>;
}

export function createDataSourceAuditPageVM(
  services: DataSourceAuditPageServices,
): DataSourceAuditPageVM {
  // Read in the browser only: the listing needs the WebUI's session cookie.
  const [mounted, setMounted] = createSignal(false);
  onMount(() => setMounted(true));
  const [listing] = createResource<DataSourceAuditListing | null, boolean>(mounted, async ready =>
    ready ? services.readAudit() : null,
  );
  return {
    settled: () => mounted() && !listing.loading,
    listing: () => listing(),
  };
}
