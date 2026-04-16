/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { A, useLocation } from '@solidjs/router';

import agentHarborLogo from '../../assets/agent-harbor-logo.svg';
import { Breadcrumbs } from './Breadcrumbs';
import { ExecutorSummary } from './ExecutorSummary';

export const Navbar = () => {
  const location = useLocation();

  const isActive = (path: string) => location.pathname === path;

  return (
    <header class="border-b border-white/10 bg-gray-950/80 px-6 py-4 backdrop-blur-md">
      <div class="flex items-center">
        <div class="flex items-center space-x-3">
          <img
            src={agentHarborLogo}
            alt="Agent Harbor Logo"
            class="h-8 w-8 drop-shadow-[0_0_8px_rgba(0,255,247,0.4)]"
            width="32"
            height="32"
          />
          <h1 class="font-mono text-lg font-bold tracking-tight text-white">Agent Harbor</h1>
        </div>
        <Breadcrumbs />
        <nav class="flex items-center space-x-1" aria-label="Primary">
          <ExecutorSummary />
          <A
            href="/settings"
            class={`
              rounded-lg px-4 py-2 font-mono text-sm font-medium transition-all duration-200
              focus-visible:ring-2 focus-visible:ring-cyan-400
              focus-visible:ring-offset-2 focus-visible:ring-offset-gray-950
            `}
            classList={{
              'bg-gray-800 text-white': isActive('/settings'),
              'text-gray-400 hover:text-white hover:bg-gray-800/50': !isActive('/settings'),
            }}
            aria-current={location.pathname === '/settings' ? 'page' : undefined}
          >
            <span aria-hidden="true">⚙️</span> Settings
          </A>
        </nav>
      </div>
    </header>
  );
};
