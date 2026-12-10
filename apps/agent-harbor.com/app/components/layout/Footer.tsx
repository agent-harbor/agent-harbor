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
        <div className="flex items-center gap-6">
          <a
            href="https://x.com/agent_harbor"
            target="_blank"
            rel="noopener noreferrer"
            className="text-on-surface-variant hover:text-primary-fixed transition-colors"
            aria-label="X (Twitter)"
          >
            <svg className="w-5 h-5" viewBox="0 0 24 24" fill="currentColor">
              <path d="M18.244 2.25h3.308l-7.227 8.26 8.502 11.24H16.17l-5.214-6.817L4.99 21.75H1.68l7.73-8.835L1.254 2.25H8.08l4.713 6.231zm-1.161 17.52h1.833L7.084 4.126H5.117z" />
            </svg>
          </a>
          <a
            href="https://www.linkedin.com/company/agent-harbor/posts/?feedView=all"
            target="_blank"
            rel="noopener noreferrer"
            className="text-on-surface-variant hover:text-primary-fixed transition-colors"
            aria-label="LinkedIn"
          >
            <svg className="w-5 h-5" viewBox="0 0 24 24" fill="currentColor">
              <path d="M20.447 20.452h-3.554v-5.569c0-1.328-.027-3.037-1.852-3.037-1.853 0-2.136 1.445-2.136 2.939v5.667H9.351V9h3.414v1.561h.046c.477-.9 1.637-1.85 3.37-1.85 3.601 0 4.267 2.37 4.267 5.455v6.286zM5.337 7.433a2.062 2.062 0 0 1-2.063-2.065 2.064 2.064 0 1 1 2.063 2.065zm1.782 13.019H3.555V9h3.564v11.452zM22.225 0H1.771C.792 0 0 .774 0 1.729v20.542C0 23.227.792 24 1.771 24h20.451C23.2 24 24 23.227 24 22.271V1.729C24 .774 23.2 0 22.222 0h.003z" />
            </svg>
          </a>
          <a
            href="/security"
            className="text-on-surface-variant hover:text-primary-fixed transition-colors font-label text-sm"
          >
            Security
          </a>
          <a
            href="https://docs.agent-harbor.com/"
            target="_blank"
            rel="noopener noreferrer"
            className="text-on-surface-variant hover:text-primary-fixed transition-colors font-label text-sm"
          >
            Documentation
          </a>
        </div>
      </div>
    </footer>
  );
}
