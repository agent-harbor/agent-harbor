/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The data-source audit table view (SDS6): timestamps stay single-line so
 * ISO-8601 values do not wrap onto two lines in narrow or wide tables.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import { DataSourceAuditPageView } from '../DataSourceAuditPageView';
import { createDataSourceAuditPageVM } from '../data-source-audit-page-vm';
import { createStandInDataSourceAuditServices } from '../../../stand-ins/data-source-audit';

afterEach(cleanup);

describe('DataSourceAuditPageView', () => {
  it('keeps ISO-8601 timestamps on a single line', async () => {
    const vm = createDataSourceAuditPageVM(createStandInDataSourceAuditServices());
    render(() => <DataSourceAuditPageView vm={vm} />);

    const rows = await screen.findAllByTestId('data-source-audit-record');
    expect(rows.length).toBeGreaterThan(0);
    for (const row of rows) {
      const timeCell = row.querySelector('td');
      expect(timeCell).not.toBeNull();
      expect(timeCell!.className).toContain('whitespace-nowrap');
    }
  });
});
