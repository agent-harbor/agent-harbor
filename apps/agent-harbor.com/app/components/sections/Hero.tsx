/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export default function Hero() {
  return (
    <section className="pt-32 pb-0 px-8 max-w-7xl mx-auto flex flex-col items-center text-center">
      <div className="inline-block px-4 py-1.5 mb-6 border border-outline-variant/40 rounded-full bg-surface-container-low">
        <span className="font-label text-xs tracking-widest uppercase text-on-surface-variant">
          Long horizon agent orchestration layer
        </span>
      </div>

      <h1 className="font-headline text-5xl md:text-7xl font-bold tracking-tight mb-8 text-on-surface max-w-4xl">
        Deploy Fleets of <span className="text-primary">Agents</span>
      </h1>

      <p className="font-body text-xl text-on-surface-variant max-w-2xl mb-8" data-no-matrix-hover>
        Deploy, observe, and debug complex engineering workflows in sandboxed environments 10x more
        performant than git worktrees.
      </p>

      {/* Terminal Demo */}
      <div className="w-full max-w-5xl aspect-video rounded-xl bg-surface-container-lowest border border-outline-variant/30 shadow-2xl overflow-hidden relative group">
        <div className="absolute top-0 w-full h-8 bg-surface-container-high px-4 flex items-center gap-2">
          <div className="w-2.5 h-2.5 rounded-full bg-red-500/50" />
          <div className="w-2.5 h-2.5 rounded-full bg-amber-500/50" />
          <div className="w-2.5 h-2.5 rounded-full bg-emerald-500/50" />
          <div className="ml-4 text-[10px] font-mono text-on-surface-variant uppercase tracking-widest">
            agent_session_primary
          </div>
        </div>
        <div className="p-8 pt-12 font-mono text-sm text-primary/80 overflow-hidden h-full flex items-start">
          <div className="flex gap-3">
            <span className="text-secondary">$</span>
            <span className="border-r-2 border-primary animate-pulse pr-1"> </span>
          </div>
        </div>
      </div>
    </section>
  );
}
