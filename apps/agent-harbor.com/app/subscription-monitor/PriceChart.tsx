/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

const maxPrice = 75;

const providers = [
  { name: 'Cursor Ultra', price: 75.0 },
  { name: 'Claude Max', price: 60.0 },
  { name: 'Gemini Pro', price: 50.0 },
  { name: 'Codex Pro', price: 45.0 },
  { name: 'Cursor Pro+', price: 40.0 },
  { name: 'Copilot Pro', price: 36.0 },
  { name: 'Claude Pro', price: 30.0 },
  { name: 'Codex Plus', price: 25.0 },
  { name: 'Cursor Pro', price: 20.0 },
  { name: 'Codex Go', price: 12.0 },
  { name: 'OpenCode', price: 8.0 },
];

export default function PriceChart() {
  return (
    <section className="xl:col-span-2 bg-surface-container-low rounded-xl p-8 transition-colors duration-300 hover:bg-surface-container-high border border-outline-variant/10 shadow-[0px_20px_40px_rgba(0,0,0,0.2)]">
      <div className="flex justify-between items-center mb-8">
        <h3 className="font-headline text-xl font-semibold">Implied Price per Million Tokens</h3>
        <span className="material-symbols-outlined text-on-surface-variant">bar_chart</span>
      </div>
      <div className="h-80 border-b border-outline-variant/20 pb-4 relative">
        {/* Grid lines */}
        <div className="absolute inset-0 flex flex-col justify-between pointer-events-none border-t border-outline-variant/10">
          <div className="w-full h-[1px] bg-outline-variant/10" />
          <div className="w-full h-[1px] bg-outline-variant/10" />
          <div className="w-full h-[1px] bg-outline-variant/10" />
          <div className="w-full h-[1px] bg-outline-variant/10" />
        </div>
        {/* Bars */}
        <div className="relative flex justify-between gap-2 h-full z-10 px-2">
          {providers.map(p => {
            const pct = (p.price / maxPrice) * 100;
            return (
              <div key={p.name} className="relative flex-1 max-w-[40px] group h-full">
                <div
                  className="absolute bottom-0 left-0 right-0 bg-primary/80 group-hover:bg-primary transition-all rounded-t-sm"
                  style={{ height: `${pct}%` }}
                />
                {/* Price value centered in bar */}
                <span
                  className="absolute left-0 right-0 flex items-center justify-center font-label text-[10px] text-on-primary/80 pointer-events-none select-none"
                  style={{ bottom: '0', height: `${pct}%` }}
                >
                  ${p.price}
                </span>
                <span className="absolute -bottom-6 left-1/2 font-label text-xs text-on-surface-variant rotate-45 origin-left w-16 whitespace-nowrap">
                  {p.name}
                </span>
              </div>
            );
          })}
        </div>
      </div>
      <div className="h-8" />
    </section>
  );
}
