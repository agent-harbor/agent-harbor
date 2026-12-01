'use client';

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Client-side Marketplace browser: fetches the published-Extension catalog from the
 * Agent Harbor REST server (`GET /api/v1/marketplace/extensions`) and renders the
 * search box + capability-review catalog. This app is a static export, so the
 * data is fetched in the browser rather than server-side. The presentational
 * rendering lives in the framework-agnostic `MarketplaceCatalog` so it can be
 * unit-tested without a DOM or API server.
 */

import * as React from 'react';
import MarketplaceCatalog from './MarketplaceCatalog';
import type { MarketplaceBrowseResponse, MarketplaceExtensionSummary } from './types';

/**
 * Resolve the REST API base URL. Prefers a build-time
 * `NEXT_PUBLIC_AH_API_BASE_URL`; otherwise derives it from the current origin
 * (so a same-origin deployment works with no configuration), falling back to the
 * local dev server.
 */
function apiBaseUrl(): string {
  const configured = process.env.NEXT_PUBLIC_AH_API_BASE_URL;
  if (configured && configured.length > 0) {
    return configured.replace(/\/+$/, '');
  }
  if (typeof window !== 'undefined' && window.location?.origin) {
    return `${window.location.origin}/api/v1`;
  }
  return 'http://localhost:3001/api/v1';
}

type LoadState =
  | { status: 'loading' }
  | { status: 'error'; message: string }
  | { status: 'ready'; extensions: MarketplaceExtensionSummary[]; registry: string };

export default function MarketplaceBrowser() {
  const [query, setQuery] = React.useState('');
  const [state, setState] = React.useState<LoadState>({ status: 'loading' });

  React.useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();

    async function load() {
      try {
        const response = await fetch(`${apiBaseUrl()}/marketplace/extensions`, {
          signal: controller.signal,
          headers: { Accept: 'application/json' },
        });
        if (!response.ok) {
          throw new Error(`registry browse failed (${response.status})`);
        }
        const body = (await response.json()) as MarketplaceBrowseResponse;
        if (!cancelled) {
          setState({
            status: 'ready',
            extensions: body.extensions ?? [],
            registry: body.registry ?? '',
          });
        }
      } catch (error) {
        if (cancelled || (error instanceof DOMException && error.name === 'AbortError')) {
          return;
        }
        const message = error instanceof Error ? error.message : 'unknown error';
        setState({ status: 'error', message });
      }
    }

    void load();
    return () => {
      cancelled = true;
      controller.abort();
    };
  }, []);

  return (
    <div>
      <div className="mb-6">
        <label htmlFor="marketplace-search" className="sr-only">
          Search Extensions
        </label>
        <input
          id="marketplace-search"
          type="search"
          value={query}
          onChange={event => setQuery(event.target.value)}
          placeholder="Search Extensions by name or description…"
          className="w-full rounded-lg border border-white/10 bg-black/30 px-4 py-2.5 text-sm text-white placeholder-gray-500 focus:border-brand focus:outline-none"
        />
      </div>

      {state.status === 'loading' && <p className="text-gray-400">Loading the catalog…</p>}

      {state.status === 'error' && (
        <p className="rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-300">
          Could not load the Marketplace catalog: {state.message}
        </p>
      )}

      {state.status === 'ready' && (
        <>
          {state.registry && (
            <p className="mb-4 text-xs text-gray-500">
              Registry: <span className="font-mono">{state.registry}</span>
            </p>
          )}
          <MarketplaceCatalog extensions={state.extensions} query={query} />
        </>
      )}
    </div>
  );
}
