/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useState, useEffect } from 'react';
import Image from 'next/image';
import { scrollToElementOrNavigate } from '../../lib/utils';
import { docsUrl, loginUrl } from '../../lib/constants';

/** A page the navbar can mark as the one being viewed. */
export type NavbarPage = 'home' | 'security';

/**
 * The navbar's links. They are absolute (`/`, `/#capabilities`) because the
 * navbar renders on every page, not only the home page.
 */
const navLinks: { label: string; href: string; page?: NavbarPage }[] = [
  { label: 'Home', href: '/', page: 'home' },
  { label: 'Features', href: '/#capabilities' },
  { label: 'Security', href: '/security', page: 'security' },
  { label: 'Docs', href: docsUrl },
];

export default function Navbar({ current = 'home' }: { current?: NavbarPage }) {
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
        {/* `min-w-0` + `truncate` let the wordmark yield instead of pushing the
            Log in button off a narrow viewport — before this navbar had nothing
            on its right-hand side at mobile widths, so nothing could overflow. */}
        <div className="flex items-center gap-2 min-w-0">
          <Image src="/logo.png" alt="Agent Harbor" width={28} height={28} />
          <span
            className={`text-xl sm:text-2xl font-black tracking-tighter text-on-surface font-headline truncate transition-opacity duration-500 ease-in-out ${scrolled ? 'opacity-0 pointer-events-none' : 'opacity-100'}`}
          >
            Agent Harbor
          </span>
        </div>
        {/* The nav links collapse on narrow viewports, but Log in stays pinned
            to the top-right corner at every breakpoint — it is the entry point
            for existing users and must never be the thing that gets hidden. */}
        <div className="flex gap-4 md:gap-8 items-center">
          {navLinks.map(link => {
            const isCurrent = link.page !== undefined && link.page === current;
            return (
              <a
                key={link.label}
                href={link.href}
                aria-current={isCurrent ? 'page' : undefined}
                className={`hidden md:inline-block font-label text-sm ${
                  isCurrent
                    ? 'text-primary font-bold border-b-2 border-primary pb-1'
                    : 'text-on-surface-variant font-medium hover:text-primary transition-colors duration-300'
                }`}
              >
                {link.label}
              </a>
            );
          })}
          <button
            onClick={() => scrollToElementOrNavigate('install')}
            className="hidden md:inline-block bg-primary text-on-primary px-6 py-2 font-bold font-label text-sm transition-transform active:scale-95 shadow-[0px_0px_15px_-2px_#8ff5ff] cursor-pointer"
          >
            Install
          </button>
          <a
            href={loginUrl}
            data-login-link
            className="shrink-0 whitespace-nowrap border border-primary/60 text-primary px-4 py-1.5 md:px-5 md:py-2 font-bold font-label text-xs md:text-sm hover:bg-primary hover:text-on-primary transition-colors duration-300"
          >
            Log in
          </a>
        </div>
      </div>
    </nav>
  );
}
