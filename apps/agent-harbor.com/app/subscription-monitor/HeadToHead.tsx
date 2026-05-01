/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

const plans = [
  'Claude Pro',
  'Claude Max',
  'Codex Go',
  'Codex Plus',
  'Codex Pro',
  'OpenCode',
  'Gemini Pro',
  'Cursor Pro',
  'Cursor Pro+',
  'Cursor Ultra',
  'Copilot Pro',
];

export default function HeadToHead() {
  return (
    <section className="bg-surface-container-low rounded-xl p-8 transition-colors duration-300 hover:bg-surface-container-highest border border-outline-variant/10 flex flex-col shadow-[0px_20px_40px_rgba(0,0,0,0.3)]">
      <h3 className="font-headline text-xl font-semibold mb-6 flex items-center gap-2">
        <span className="material-symbols-outlined text-primary">compare_arrows</span>
        Head-to-Head
      </h3>
      <div className="space-y-4 mb-8 flex-1">
        <div>
          <label className="font-label text-xs text-on-surface-variant mb-1 block">Plan A</label>
          <select className="w-full bg-surface-container border border-outline-variant/20 rounded-md py-2 px-3 text-on-surface font-body text-sm focus:border-primary focus:ring-1 focus:ring-primary outline-none transition-all appearance-none">
            {plans.map(p => (
              <option key={p}>{p}</option>
            ))}
          </select>
        </div>
        <div className="flex justify-center text-on-surface-variant">
          <span className="material-symbols-outlined">swap_vert</span>
        </div>
        <div>
          <label className="font-label text-xs text-on-surface-variant mb-1 block">Plan B</label>
          <select
            defaultValue="Copilot Pro"
            className="w-full bg-surface-container border border-outline-variant/20 rounded-md py-2 px-3 text-on-surface font-body text-sm focus:border-primary focus:ring-1 focus:ring-primary outline-none transition-all appearance-none"
          >
            {plans.map(p => (
              <option key={p}>{p}</option>
            ))}
          </select>
        </div>
      </div>
      <button className="w-full bg-primary text-on-primary py-3 rounded-md font-medium hover:shadow-[0_0_15px_-2px_rgba(143,245,255,0.6)] transition-all cursor-pointer">
        Compare Metrics
      </button>
    </section>
  );
}
