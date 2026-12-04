/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure presentational renderer for the Marketplace browse catalog. Given the
 * already-fetched published-Extension summaries plus a search `query`, it renders
 * one card per matching Extension with a "declared capabilities" review panel
 * surfacing the audit surface a reviewer inspects BEFORE install: the MCP hosts
 * the Extension reaches, the credentials it requires (with their capability scopes),
 * and the plugins it installs.
 *
 * This component is intentionally free of data-fetching and browser-only APIs so
 * it can be rendered to static markup in tests (`test/marketplace-page.test.tsx`)
 * without a DOM or an API server. `MarketplaceBrowser` wraps it with the live
 * fetch + search-input state.
 */

import * as React from 'react';
import type { MarketplaceExtensionSummary } from './types';

export interface MarketplaceCatalogProps {
  /** The published-Extension summaries fetched from the browse endpoint. */
  extensions: MarketplaceExtensionSummary[];
  /** The active search term (matched against name + description). */
  query?: string;
}

/** Case-insensitive match of an Extension against a search term. */
function matchesQuery(extension: MarketplaceExtensionSummary, needle: string): boolean {
  if (needle.length === 0) {
    return true;
  }
  const haystack = `${extension.name} ${extension.description}`.toLowerCase();
  return haystack.includes(needle);
}

/** A small pill/badge. */
function Badge({
  children,
  tone = 'neutral',
}: {
  children: React.ReactNode;
  tone?: 'neutral' | 'warn';
}) {
  const toneClass =
    tone === 'warn'
      ? 'border-amber-500/40 bg-amber-500/10 text-amber-300'
      : 'border-white/10 bg-white/5 text-gray-300';
  return (
    <span
      className={`inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-medium ${toneClass}`}
    >
      {children}
    </span>
  );
}

/** The declared-capability / credential-scope review panel for one Extension. */
function CapabilityReview({ extension }: { extension: MarketplaceExtensionSummary }) {
  const mcpServers = extension.mcpServers ?? [];
  const credentials = extension.credentials ?? [];
  const plugins = extension.plugins ?? [];
  const skills = extension.skills ?? [];
  const hasCapabilities = mcpServers.length > 0 || credentials.length > 0 || plugins.length > 0;

  return (
    <div className="mt-4 rounded-lg border border-white/10 bg-black/20 p-4" data-capability-review>
      <h4 className="mb-3 text-sm font-semibold text-white">Declared capabilities</h4>

      {!hasCapabilities && (
        <p className="text-sm text-gray-400" data-no-capabilities>
          No MCP servers, credentials, or plugins — this Extension ships skills only.
        </p>
      )}

      {mcpServers.length > 0 && (
        <div className="mb-3">
          <p className="mb-1 text-xs uppercase tracking-wide text-gray-500">MCP servers</p>
          <ul className="space-y-1">
            {mcpServers.map(server => (
              <li key={server.name} className="text-sm text-gray-300" data-mcp-server={server.name}>
                <span className="font-medium text-white">{server.name}</span>{' '}
                <Badge>{server.transport}</Badge>{' '}
                {server.url && (
                  <span className="text-gray-400" data-mcp-host={server.url}>
                    reaches {server.url}
                  </span>
                )}
                {server.command && (
                  <span className="text-gray-400" data-mcp-command={server.command}>
                    runs {server.command}
                  </span>
                )}
              </li>
            ))}
          </ul>
        </div>
      )}

      {credentials.length > 0 && (
        <div className="mb-3">
          <p className="mb-1 text-xs uppercase tracking-wide text-gray-500">
            Credentials &amp; scopes
          </p>
          <ul className="space-y-1">
            {credentials.map(cred => (
              <li key={cred.name} className="text-sm text-gray-300" data-credential={cred.name}>
                <span className="font-medium text-white">{cred.name}</span>{' '}
                <Badge>{cred.kind}</Badge>
                {cred.injectAs && (
                  <span className="ml-1 text-gray-500" data-credential-inject={cred.injectAs}>
                    → {cred.injectAs}
                  </span>
                )}
                {(cred.scopes ?? []).length > 0 && (
                  <span className="ml-1">
                    {(cred.scopes ?? []).map(scope => (
                      <span key={scope} className="ml-1" data-credential-scope={scope}>
                        <Badge tone="warn">{scope}</Badge>
                      </span>
                    ))}
                  </span>
                )}
              </li>
            ))}
          </ul>
        </div>
      )}

      {plugins.length > 0 && (
        <div className="mb-3">
          <p className="mb-1 text-xs uppercase tracking-wide text-gray-500">Plugins</p>
          <div className="flex flex-wrap gap-1">
            {plugins.map(plugin => (
              <span key={plugin} data-plugin={plugin}>
                <Badge>{plugin}</Badge>
              </span>
            ))}
          </div>
        </div>
      )}

      {skills.length > 0 && (
        <div>
          <p className="mb-1 text-xs uppercase tracking-wide text-gray-500">Skills</p>
          <p className="text-sm text-gray-400">{skills.length} skill file(s)</p>
        </div>
      )}
    </div>
  );
}

/** One Extension card: identity + versions + publisher + capability review. */
function ExtensionCard({ extension }: { extension: MarketplaceExtensionSummary }) {
  const versions = extension.versions ?? [];
  return (
    <article
      className="rounded-xl border border-white/10 bg-white/[0.02] p-5"
      data-extension-name={extension.name}
      data-privileged={extension.privileged ? 'true' : 'false'}
    >
      <header className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h3 className="text-lg font-semibold text-white">{extension.name}</h3>
          <p className="mt-1 text-sm text-gray-400">{extension.description}</p>
        </div>
        <div className="flex flex-col items-end gap-1">
          <Badge>v{extension.latestVersion}</Badge>
          {extension.privileged && <Badge tone="warn">privileged</Badge>}
        </div>
      </header>

      <dl className="mt-3 grid grid-cols-1 gap-1 text-sm sm:grid-cols-2">
        <div className="flex gap-2">
          <dt className="text-gray-500">Publisher</dt>
          <dd className="text-gray-300" data-publisher={extension.publisherId}>
            {extension.publisherId || 'unknown'}
          </dd>
        </div>
        <div className="flex gap-2">
          <dt className="text-gray-500">Versions</dt>
          <dd className="text-gray-300">{versions.length > 0 ? versions.join(', ') : '—'}</dd>
        </div>
      </dl>

      <CapabilityReview extension={extension} />
    </article>
  );
}

export default function MarketplaceCatalog({ extensions, query = '' }: MarketplaceCatalogProps) {
  const needle = query.trim().toLowerCase();
  const visible = extensions.filter(extension => matchesQuery(extension, needle));

  if (visible.length === 0) {
    return (
      <p className="text-gray-400" data-empty-catalog>
        {extensions.length === 0
          ? 'No Extensions are published in this registry yet.'
          : `No Extensions match “${query}”.`}
      </p>
    );
  }

  return (
    <div className="grid grid-cols-1 gap-4" data-catalog data-catalog-count={visible.length}>
      {visible.map(extension => (
        <ExtensionCard key={extension.name} extension={extension} />
      ))}
    </div>
  );
}
