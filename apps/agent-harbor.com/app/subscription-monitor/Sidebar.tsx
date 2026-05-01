/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

const navItems = [
  { icon: 'toll', label: 'Token Metrics', href: '#token-metrics', active: true },
  { icon: 'timer', label: 'Session Metrics', href: '#session-metrics', active: false },
  { icon: 'public', label: 'Geographic Data', href: '#geographic-data', active: false },
  { icon: 'science', label: 'Methodology', href: '#methodology', active: false },
];

const bottomItems = [{ icon: 'help', label: 'Support', href: '/support' }];

export default function Sidebar() {
  return (
    <aside className="bg-surface-container-low font-body text-sm h-[calc(100vh-4rem)] w-64 border-r border-outline-variant/10 hidden lg:flex flex-col py-6 sticky top-16">
      <nav className="flex-1 px-4 space-y-1">
        {navItems.map(item =>
          item.active ? (
            <span
              key={item.label}
              className="flex items-center gap-3 px-3 py-2 bg-linear-to-r from-primary/10 to-transparent text-primary border-l-2 border-primary rounded-r-lg"
            >
              <span className="material-symbols-outlined text-lg">{item.icon}</span>
              <span>{item.label}</span>
            </span>
          ) : (
            <a
              key={item.label}
              href="#"
              className="flex items-center gap-3 px-3 py-2 text-on-surface-variant hover:bg-surface-container-high hover:text-on-surface rounded-lg transition-all duration-200 hover:translate-x-1 active:bg-surface-container-highest"
            >
              <span className="material-symbols-outlined text-lg">{item.icon}</span>
              <span>{item.label}</span>
            </a>
          ),
        )}
      </nav>
      <div className="bg-surface-container h-[1px] w-full mb-4" />
      <div className="px-4 space-y-1">
        {bottomItems.map(item => (
          <a
            key={item.label}
            href={item.href}
            className="flex items-center gap-3 px-3 py-2 text-on-surface-variant hover:text-on-surface transition-colors text-sm"
          >
            <span className="material-symbols-outlined text-lg">{item.icon}</span>
            <span>{item.label}</span>
          </a>
        ))}
      </div>
    </aside>
  );
}
