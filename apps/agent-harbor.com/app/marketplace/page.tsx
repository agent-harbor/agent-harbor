/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Metadata } from 'next';
import Link from 'next/link';
import Navbar from '../components/layout/Navbar';
import Footer from '../components/layout/Footer';
import MarketplaceBrowser from '../components/marketplace/MarketplaceBrowser';

export const metadata: Metadata = {
  title: 'Extensions Marketplace — Agent Harbor',
  description:
    'Browse and search Extensions published to the Agent Harbor Marketplace. Review each Extension’s declared capabilities and credential scopes before installing.',
};

export default function Marketplace() {
  return (
    <>
      <div className="fixed inset-0 bg-grid-pattern pointer-events-none z-0"></div>
      <div className="fixed inset-0 bg-gradient-to-b from-gray-950 via-transparent to-gray-950 pointer-events-none z-0"></div>

      <Navbar />

      <main className="relative z-10 min-h-screen pt-32 pb-16">
        <div className="max-w-4xl mx-auto px-4 sm:px-6 lg:px-8">
          <h1 className="text-4xl font-bold text-white mb-3">Extensions Marketplace</h1>
          <p className="text-gray-300 mb-8 max-w-2xl">
            Browse Extensions published to a signed Marketplace registry. Each Extension lists its
            available versions and publisher, and — before you install — its declared capabilities:
            the MCP servers it reaches, the credentials it requires (with their scopes), and the
            plugins it installs.
          </p>

          <MarketplaceBrowser />

          <section className="mt-12">
            <Link href="/" className="inline-flex items-center text-brand hover:underline">
              ← Back to Home
            </Link>
          </section>
        </div>
      </main>

      <Footer />
    </>
  );
}
