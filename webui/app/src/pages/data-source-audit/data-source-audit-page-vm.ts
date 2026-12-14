/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The data-source audit page's ViewModel (SDS6, WTA-AREQ4): the listing,
 * read in the browser only (it needs the WebUI's session cookie), and each
 * record's row as the page shows it: ids, counts and grants, never content.
 */

import { createResource, createSignal, onMount, type Accessor } from 'solid-js';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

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

/** A history read's details: how many items and bytes it returned, and their masking. */
function readDetails(detail: DataSourceAuditRecord['detail']): string {
  return [itemCount(detail?.itemCount ?? 0), byteCount(detail?.bytes ?? 0), masking(detail)].join(
    ', ',
  );
}

// The English singulars read "items" and "bytes" as the page always has
// (data-source-audit-page-vm.test.ts pins "1 items"); a translation gives each
// plural category its own grammatical form.
const itemCount = (count: number) =>
  format(
    tn(
      '{$count} items',
      '{$count} items',
      { count },
      { comment: 'Items a history read returned.' },
    ),
  );
const byteCount = (count: number) =>
  format(
    tn(
      '{$count} bytes',
      '{$count} bytes',
      { count },
      { comment: 'Bytes a history read returned.' },
    ),
  );

/** Whether a read lifted the masking, or how many secrets stayed masked. */
function masking(detail: DataSourceAuditRecord['detail']): string {
  if (detail?.maskingLifted) {
    return format(t({ comment: 'A history read that showed its secrets unmasked.' })`unmasked`);
  }
  const count = detail?.masked ?? 0;
  return format(tn('{$count} masked', '{$count} masked', { count }));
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
    details: record.verb === 'data-source.read' ? readDetails(detail) : (detail?.method ?? ''),
  };
}

/** The chain's state as the page states it. */
export function chainLine(listing: DataSourceAuditListing): string {
  if (listing.chain?.verified) return format(t`Audit chain: verified.`);
  const brokenAt =
    listing.chain?.brokenAt ??
    format(t({ comment: 'Where the audit chain breaks is not known.' })`unknown link`);
  return format(
    t({
      comment: 'The placeholder is the record where the chain breaks, e.g. "seq 3".',
    })`Audit chain: BROKEN (${brokenAt}).`,
  );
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
