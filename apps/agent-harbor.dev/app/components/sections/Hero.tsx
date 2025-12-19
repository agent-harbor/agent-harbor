/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useState } from 'react';
import { scrollToElement } from '../../lib/utils';

export default function Hero() {
  const [activeIndex, setActiveIndex] = useState(0);

  useEffect(() => {
    const interval = setInterval(() => {
      setActiveIndex(prev => (prev + 1) % 3);
    }, 3000);

    return () => clearInterval(interval);
  }, []);

  return (
    <section className="relative z-10 pt-20 pb-24 lg:pt-32 lg:pb-32 overflow-hidden">
      <div className="max-w-6xl mx-auto px-4 sm:px-6 lg:px-8">
        <p className="text-brand font-mono text-sm mb-8">// LONG-HORIZON CODING AGENT HARNESS</p>

        <h1 className="text-5xl md:text-6xl font-extrabold tracking-tight text-white mb-6">
          <s className="text-gray-500">Babysit</s>
          <span className="text-transparent bg-clip-text bg-gradient-to-r from-brand to-cyan-200 neon-text">
            {' '}
            Unleash Your Agents.
          </span>
        </h1>

        {/* <p className="text-2xl md:text-3xl font-mono text-gray-400 mb-8 font-medium">
          Stop babysitting. Start shipping.
        </p> */}

        <p className="text-lg text-white max-w-2xl leading-relaxed mb-16">
          Let{' '}
          <span className="rotating-text text-brand">
            <span className={`word ${activeIndex === 0 ? 'active' : ''}`}>Claude</span>
            <span className={`word ${activeIndex === 1 ? 'active' : ''}`}>Gemini</span>
            <span className={`word ${activeIndex === 2 ? 'active' : ''}`}>Codex</span>
          </span>{' '}
          run <strong>for hours</strong>.
          <br />
          Entire features, migrations, refactors.
          <br />
          Copy-on-write filesystem that's <strong>10x faster</strong> than git worktrees.
        </p>

        {/* Video frame placeholder - hidden for now
        <div className="mb-8">
          <div className="relative bg-gray-900 rounded-xl overflow-hidden border border-gray-800 aspect-video lg:aspect-auto lg:h-[calc(100vh-300px)] max-h-[600px] lg:max-h-none shadow-2xl max-w-4xl" style={{ boxShadow: '0 0 40px rgba(0, 255, 247, 0.3)' }}>
            <div className="absolute inset-0 bg-gradient-to-br from-gray-800/50 to-gray-900/50 flex items-center justify-center">
              <div className="text-center">
                <div className="inline-flex items-center justify-center w-20 h-20 rounded-full bg-brand/20 border border-brand/50 mb-4">
                  <svg className="w-10 h-10 text-brand" fill="currentColor" viewBox="0 0 24 24">
                    <path d="M8 5v14l11-7z" />
                  </svg>
                </div>
                <p className="text-gray-400 font-mono text-sm">4hr Refactor with Agent Harbor</p>
              </div>
            </div>
          </div>
        </div>
        */}

        <div className="flex flex-col sm:flex-row justify-start gap-4">
          <button
            onClick={() => scrollToElement('early-access')}
            className="px-8 py-3 rounded-lg bg-brand text-black font-mono font-bold hover:bg-brand-hover transition-all shadow-[0_0_20px_rgba(0,255,247,0.4)] hover:shadow-[0_0_30px_rgba(0,255,247,0.6)] transform hover:-translate-y-0.5 cursor-pointer"
          >
            Be an early tester
          </button>
        </div>
      </div>
    </section>
  );
}
