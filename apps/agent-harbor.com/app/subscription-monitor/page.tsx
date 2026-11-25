/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Metadata } from 'next';
import MonitorNavbar from './MonitorNavbar';
import MonitorFooter from './MonitorFooter';
import PriceChart from './PriceChart';
import HeadToHead from './HeadToHead';
import TokenLimitsChart from './TokenLimitsChart';
import Methodology from './Methodology';
import Sidebar from './Sidebar';

export const metadata: Metadata = {
  title: 'Subscription Monitor — Agent Harbor',
  description:
    'Demystify what every AI subscription gets you. Compare prices, tokens, and value across leading LLM providers.',
};

export default function SubscriptionMonitor() {
  return (
    <>
      <MonitorNavbar />

      <div className="flex min-h-screen pt-16">
        <Sidebar />

        <main className="flex-1 overflow-y-auto p-8 lg:p-12">
          <header className="mb-12 max-w-4xl">
            <h1 className="font-headline text-4xl lg:text-5xl font-bold tracking-tight mb-4 text-on-surface">
              Subscription Monitor
            </h1>
            <p className="font-body text-lg text-on-surface-variant">
              Demystify what every AI subscription gets you.
            </p>
          </header>

          <div className="grid grid-cols-1 xl:grid-cols-3 gap-8 mb-12">
            <PriceChart />
            <HeadToHead />
          </div>

          <TokenLimitsChart />

          <Methodology />
        </main>
      </div>

      <MonitorFooter />
    </>
  );
}
