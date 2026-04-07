/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useState, useEffect } from 'react';
import Image from 'next/image';
import { scrollToElement } from '../../lib/utils';

export default function Navbar() {
  const [scrolled, setScrolled] = useState(false);

  useEffect(() => {
    const onScroll = () => setScrolled(window.scrollY > 20);
    onScroll();
    window.addEventListener('scroll', onScroll, { passive: true });
    return () => window.removeEventListener('scroll', onScroll);
  }, []);

  return (
    <nav className="fixed top-0 w-full z-50" data-no-matrix-hover>
      {/* Background overlay — fades in on scroll */}
      <div
        className="absolute inset-0 bg-surface/80 backdrop-blur-md border-b border-outline-variant/10 transition-opacity duration-500"
        style={{ opacity: scrolled ? 1 : 0 }}
      />
      <div className="relative flex justify-between items-center max-w-7xl mx-auto px-8 py-4">
        <div className="flex items-center gap-2">
          <Image src="/logo.png" alt="Agent Harbor" width={28} height={28} />
          <span
            className={`text-2xl font-black tracking-tighter text-on-surface font-headline transition-opacity duration-500 ease-in-out ${scrolled ? 'opacity-0 pointer-events-none' : 'opacity-100'}`}
          >
            Agent Harbor
          </span>
        </div>
        <div className="hidden md:flex gap-8 items-center">
          <a
            href="#"
            className="text-primary font-bold border-b-2 border-primary pb-1 font-label text-sm"
          >
            Home
          </a>
          <a
            href="#capabilities"
            className="text-on-surface-variant font-medium hover:text-primary transition-colors duration-300 font-label text-sm"
          >
            Features
          </a>
          <button
            onClick={() => scrollToElement('early-access')}
            className="bg-primary text-on-primary px-6 py-2 font-bold font-label text-sm transition-transform active:scale-95 shadow-[0px_0px_15px_-2px_#8ff5ff] cursor-pointer"
          >
            Early Access
          </button>
        </div>
      </div>
    </nav>
  );
}
