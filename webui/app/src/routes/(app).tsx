/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { RouteSectionProps } from '@solidjs/router';

import { Navbar } from '../components/layout/Navbar';
import { InboxNavigation } from '../components/common/InboxNavigation';
import { Footer } from '../components/layout/Footer';
import { HostedAuthGate } from '../components/platform/HostedAuthGate';
import { InboxProvider } from '../contexts/InboxContext';

export default function AppLayout(props: RouteSectionProps) {
  return (
    <HostedAuthGate>
      <InboxProvider>
        <div class="flex h-screen flex-col bg-surface-page">
          <Navbar inputRequired={<InboxNavigation />} />
          <main id="main" class="flex-1 overflow-hidden">
            {props.children}
          </main>
          <Footer />
        </div>
      </InboxProvider>
    </HostedAuthGate>
  );
}
