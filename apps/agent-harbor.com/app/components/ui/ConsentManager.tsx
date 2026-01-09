/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { GoogleAnalytics } from '@next/third-parties/google';
import { useCallback, useEffect, useState } from 'react';

type Consent = 'accepted' | 'rejected' | 'unset';

const STORAGE_KEY = 'cookieConsent';

export function ConsentManager() {
  const gaId = process.env.NEXT_PUBLIC_GA_ID;

  const [hydrated, setHydrated] = useState(false);
  const [consent, setConsent] = useState<Consent>('unset');

  useEffect(() => {
    try {
      const stored = localStorage.getItem(STORAGE_KEY);
      if (stored === 'accepted' || stored === 'rejected') {
        setConsent(stored);
      } else {
        setConsent('unset');
      }
    } catch {
      setConsent('unset');
    } finally {
      setHydrated(true);
    }
  }, []);

  const persist = useCallback((value: Exclude<Consent, 'unset'>) => {
    localStorage.setItem(STORAGE_KEY, value);
    setConsent(value);
  }, []);

  const handleAccept = useCallback(() => persist('accepted'), [persist]);
  const handleReject = useCallback(() => persist('rejected'), [persist]);

  if (!hydrated) return null;

  if (consent === 'accepted' && gaId) {
    return <GoogleAnalytics gaId={gaId} />;
  }

  if (consent !== 'unset') return null;

  return (
    <article
      role="dialog"
      aria-modal="true"
      className="fixed bottom-5 right-5 left-5 sm:left-auto z-50 w-[min(520px,calc(100vw-40px))] rounded-2xl border border-white bg-[#030713] p-6 shadow-[0_18px_60px_rgba(0,0,0,0.7)]"
    >
      <p className="text-sm leading-relaxed text-white/75">
        We use cookies and similar technologies to remember your preferences, enable essential site
        features, and collect anonymous analytics data via Google Analytics. By clicking Accept All,
        you consent to our use of cookies and data processing as described in our Privacy Policy.
        Click Reject to decline cookies.
      </p>
      <div className="mt-5 flex flex-col gap-2 sm:flex-row sm:justify-end">
        <button
          type="button"
          onClick={handleReject}
          className="inline-flex items-center justify-center rounded-lg px-4 py-3 text-sm font-semibold transition border border-white/15 text-white/90 hover:bg-white/5 focus:outline-none focus:ring-2 focus:ring-white/30 cursor-pointer"
        >
          Reject
        </button>
        <button
          type="button"
          onClick={handleAccept}
          className="inline-flex items-center justify-center rounded-lg px-4 py-3 text-sm font-semibold transition border border-white/30 text-white hover:bg-white/10 focus:outline-none focus:ring-2 focus:ring-white/30 cursor-pointer"
        >
          Accept all
        </button>
      </div>
    </article>
  );
}
