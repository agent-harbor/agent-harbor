/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useRef, useState, useCallback } from 'react';

const VH_PER_PANEL = 30;

const capabilities = [
  {
    label: 'The most advanced agent sandbox',
    title: 'Isolated Execution',
    description:
      'Spawn agents in copy-on-write sandboxes that mirror your production environment without risking data integrity. Spawn new worktrees with 10x faster boot-up time and >100x less disk usage compared to git.',
    checks: [
      'Ephemeral Containerization',
      'State Persistence Layers',
      'Resource Quota Policing',
      'Filesystem- and network-level control',
    ],
  },
  {
    label: 'Anti-halting harness',
    title: 'Self-Healing Agents',
    description:
      'Agents that run for hours without stalling. The anti-halting harness detects stuck states, recovers context, and keeps your long-horizon tasks moving forward automatically.',
    checks: [
      'Automatic Stall Detection',
      'Context Recovery',
      'Deep research enabled',
      'Graceful Degradation',
    ],
  },
  {
    label: 'Built for professional development',
    title: 'Enterprise-Grade Workflows',
    description:
      'Advanced leader-follower orchestration for multi-OS testing. Team and agent level monitoring. Ship confidently knowing every agent action is tracked, reproducible, and verifiable across platforms.',
    checks: ['Multi-OS Validation', 'Full Session Recording', 'Audit Trail', 'Reproducible Builds'],
  },
  {
    label: 'Control plane',
    title: 'Fleet Management',
    description:
      'A unified dashboard to orchestrate, monitor, and debug your entire fleet of coding agents. Route tasks, inspect outputs, and manage resources from a single pane of glass.',
    checks: ['Real-Time Monitoring', 'Task Routing', 'Resource Management', 'Agent Telemetry'],
  },
];

export default function Capabilities() {
  const sectionRef = useRef<HTMLDivElement>(null);
  const [activeIndex, setActiveIndex] = useState(0);
  const scrollLockRef = useRef(false);

  useEffect(() => {
    const section = sectionRef.current;
    if (!section) return;

    const handleScroll = () => {
      if (scrollLockRef.current) return;

      const rect = section.getBoundingClientRect();
      const sectionHeight = section.offsetHeight;
      const viewportHeight = window.innerHeight;
      const scrolled = -rect.top;
      const scrollableRange = sectionHeight - viewportHeight;

      if (scrollableRange <= 0) return;

      const progress = Math.max(0, Math.min(1, scrolled / scrollableRange));
      const index = Math.min(capabilities.length - 1, Math.floor(progress * capabilities.length));
      setActiveIndex(index);
    };

    window.addEventListener('scroll', handleScroll, { passive: true });
    handleScroll();
    return () => window.removeEventListener('scroll', handleScroll);
  }, []);

  const scrollToPanel = useCallback((index: number) => {
    const section = sectionRef.current;
    if (!section) return;

    // Immediately show the target panel, suppress scroll handler during animation
    setActiveIndex(index);
    scrollLockRef.current = true;

    const sectionTop = section.offsetTop;
    const sectionHeight = section.offsetHeight;
    const viewportHeight = window.innerHeight;
    const scrollableRange = sectionHeight - viewportHeight;

    const targetScroll = sectionTop + (index / capabilities.length) * scrollableRange;
    window.scrollTo({ top: targetScroll, behavior: 'smooth' });

    // Re-enable scroll handler after animation settles
    setTimeout(() => {
      scrollLockRef.current = false;
    }, 600);
  }, []);

  const active = capabilities[activeIndex];

  return (
    <section
      id="capabilities"
      ref={sectionRef}
      style={{ height: `${capabilities.length * VH_PER_PANEL}vh` }}
      className="relative"
    >
      <div className="sticky top-0 h-[60vh] flex items-start pt-[10vh]">
        <div
          className="max-w-7xl mx-auto px-8 w-full grid grid-cols-1 md:grid-cols-12 gap-16"
          data-no-matrix-hover
        >
          {/* Sidebar */}
          <div className="md:col-span-4">
            <h2 className="font-headline text-3xl font-bold mb-8">Capabilities</h2>
            <ul className="space-y-6 font-label">
              {capabilities.map((cap, i) => (
                <li
                  key={i}
                  onClick={() => scrollToPanel(i)}
                  className={`flex items-center gap-4 transition-colors cursor-pointer ${
                    i === activeIndex
                      ? 'text-primary'
                      : 'text-on-surface-variant hover:text-on-surface'
                  }`}
                >
                  <div
                    className={`w-1 h-8 transition-colors ${
                      i === activeIndex ? 'bg-primary' : 'bg-outline-variant/20'
                    }`}
                  />
                  <span className={`text-xl ${i === activeIndex ? 'font-bold' : ''}`}>
                    {cap.label}
                  </span>
                </li>
              ))}
            </ul>
          </div>

          {/* Detail Card */}
          <div className="md:col-span-8 flex items-start">
            <div
              key={activeIndex}
              className="bg-surface-container-low p-12 rounded-xl border-l-4 border-primary w-full animate-fade-in"
            >
              <h3 className="font-headline text-4xl mb-6">{active.title}</h3>
              <p className="text-on-surface-variant text-lg mb-8 leading-relaxed">
                {active.description}
              </p>
              <ul className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                {active.checks.map(check => (
                  <li key={check} className="flex items-center gap-2 text-on-surface">
                    <span className="material-symbols-outlined text-primary text-sm">
                      check_circle
                    </span>
                    <span className="font-body text-sm">{check}</span>
                  </li>
                ))}
              </ul>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
