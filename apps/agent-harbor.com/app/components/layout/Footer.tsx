/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export default function Footer() {
  return (
    <footer className="w-full border-t border-outline-variant/20 bg-[#05070d]" data-no-matrix-hover>
      <div className="flex flex-col md:flex-row justify-between items-center px-8 py-12 max-w-7xl mx-auto gap-8">
        <div className="flex flex-col items-center md:items-start gap-4">
          <div className="text-lg font-bold text-on-surface font-headline tracking-tighter">
            Agent Harbor
          </div>
          <p className="text-on-surface-variant font-label text-xs tracking-widest uppercase">
            &copy; 2026 Agent Harbor.
          </p>
        </div>
        <div className="flex gap-8">
          <a
            href="#"
            className="text-on-surface-variant hover:text-primary-fixed transition-all font-label text-sm"
          >
            Privacy
          </a>
          <a
            href="#"
            className="text-on-surface-variant hover:text-primary-fixed transition-all font-label text-sm"
          >
            Terms
          </a>
          <a
            href="#"
            className="text-on-surface-variant hover:text-primary-fixed transition-all font-label text-sm"
          >
            Documentation
          </a>
        </div>
      </div>
    </footer>
  );
}
