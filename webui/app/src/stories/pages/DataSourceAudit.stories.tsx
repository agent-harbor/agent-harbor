/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Data-source audit page stories (WTA-AREQ5): the production
 * DataSourceAuditPageView over createDataSourceAuditPageVM and the stand-in
 * audit log (`stand-ins/data-source-audit.ts`), in the app frame.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { DataSourceAuditPageView } from '../../pages/data-source-audit/DataSourceAuditPageView';
import { createDataSourceAuditPageVM } from '../../pages/data-source-audit/data-source-audit-page-vm';
import { standInServices } from '../../stand-ins';
import {
  createStandInDataSourceAuditServices,
  type StandInAuditOptions,
} from '../../stand-ins/data-source-audit';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';

function page(options: StandInAuditOptions = {}) {
  const vm = createDataSourceAuditPageVM(
    standInServices(createStandInDataSourceAuditServices(options)),
  );
  return (
    <StorybookProviders>
      <AppPageFrame title="Data-source audit">
        <DataSourceAuditPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Data-Source Audit',
  component: DataSourceAuditPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof DataSourceAuditPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Reads, a refused and a granted step-up, a method change; the chain verifies. */
export const Default: Story = { render: () => page() };

/** A record was edited or removed: the chain breaks at that link. */
export const BrokenChain: Story = { render: () => page({ brokenAt: 'seq 3' }) };

/** Nothing has read the history yet. */
export const Empty: Story = { render: () => page({ records: [] }) };

/** The log cannot be read (the WebUI was not opened with a session). */
export const Unavailable: Story = { render: () => page({ unavailable: true }) };
