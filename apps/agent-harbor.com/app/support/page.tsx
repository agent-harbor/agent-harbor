/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Metadata } from 'next';
import Link from 'next/link';
import Navbar from '../components/layout/Navbar';
import Footer from '../components/layout/Footer';

export const metadata: Metadata = {
  title: 'Support — Agent Harbor',
  description: 'Contact and support information for Agent Harbor by Schelling Point Labs Inc.',
};

export default function Support() {
  return (
    <>
      <div className="fixed inset-0 bg-grid-pattern pointer-events-none z-0"></div>
      <div className="fixed inset-0 bg-gradient-to-b from-gray-950 via-transparent to-gray-950 pointer-events-none z-0"></div>

      <Navbar />

      <main className="relative z-10 min-h-screen pt-32 pb-16">
        <div className="max-w-3xl mx-auto px-4 sm:px-6 lg:px-8">
          <h1 className="text-4xl font-bold text-white mb-8">Support</h1>

          <section className="mb-12">
            <h2 className="text-2xl font-semibold text-white mb-4">Contact Us</h2>
            <p className="text-gray-300 mb-4">
              For questions, feedback, or assistance with Agent Harbor, please reach out to us:
            </p>
            <p className="text-gray-300">
              <span className="text-gray-400">Email: </span>
              <a href="mailto:support@agent-harbor.com" className="text-brand hover:underline">
                support@agent-harbor.com
              </a>
            </p>
          </section>

          <section className="mb-12">
            <h2 className="text-2xl font-semibold text-white mb-4">About the Company</h2>
            <p className="text-gray-300 mb-4">
              Agent Harbor is developed and operated by{' '}
              <strong className="text-white">Schelling Point Labs Inc.</strong>
            </p>
            <address className="text-gray-300 not-italic">
              <p>13 West Main Street</p>
              <p>c/o Telos Legal Corp</p>
              <p>Felton, DE 19943</p>
              <p>United States</p>
            </address>
          </section>

          <section>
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
