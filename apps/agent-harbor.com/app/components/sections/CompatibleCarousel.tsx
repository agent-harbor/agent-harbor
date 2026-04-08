/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import Icon from '../ui/Icon';

const tools = [
  { icon: 'terminal', name: 'Codex' },
  { icon: 'auto_fix', name: 'Claude Code' },
  { icon: 'data_object', name: 'OpenCode' },
  { icon: 'bolt', name: 'Amp' },
  { icon: 'near_me', name: 'Cursor Agent' },
  { icon: 'token', name: 'Copilot' },
  { icon: 'star', name: 'Gemini' },
];

function ToolList() {
  return (
    <div className="flex gap-16 px-8 items-center text-on-surface-variant font-headline font-bold text-2xl">
      {tools.map(tool => (
        <div
          key={tool.name}
          className="flex items-center gap-2 opacity-50 hover:opacity-100 transition-opacity"
        >
          <Icon name={tool.icon} className="w-6 h-6" /> {tool.name}
        </div>
      ))}
    </div>
  );
}

export default function CompatibleCarousel() {
  return (
    <section className="bg-surface-container-lowest py-5 overflow-hidden relative border-y border-outline-variant/20">
      <div className="max-w-7xl mx-auto px-8 mb-8">
        <span className="font-label text-xs tracking-widest uppercase text-on-surface-variant">
          Compatible with:
        </span>
      </div>
      <div className="flex gap-12 items-center animate-infinite-scroll w-max whitespace-nowrap">
        <ToolList />
        <ToolList />
      </div>
    </section>
  );
}
