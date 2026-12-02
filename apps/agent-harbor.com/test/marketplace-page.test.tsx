/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Render tests for the Marketplace browse catalog. Mirrors the app's existing
 * `node --import tsx --test` + `renderToStaticMarkup` harness (see
 * `test/mobile-layout-regression.test.tsx`) so the page's presentational
 * component is genuinely exercised without adding a new test runner. The pure
 * `MarketplaceCatalog` is rendered with fixture data; the live-fetch wrapper
 * `MarketplaceBrowser` is a thin shell over it and is covered by the rest-client
 * `browseMarketplace` Vitest suite on the data side.
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import MarketplaceCatalog from '../app/components/marketplace/MarketplaceCatalog';
import type { MarketplaceExtensionSummary } from '../app/components/marketplace/types';

const figma: MarketplaceExtensionSummary = {
  name: 'figma-wireframing',
  versions: ['1.0.0', '1.2.0'],
  latestVersion: '1.2.0',
  publisherId: 'metacraft',
  description: 'Figma design bridge',
  privileged: true,
  contentAddress: 'blake3:abcd',
  skills: ['skills/figma.md'],
  mcpServers: [{ name: 'figma', transport: 'http', url: 'https://mcp.figma.com' }],
  credentials: [
    { name: 'figma-key', kind: 'api_key', scopes: ['figma:read'], injectAs: 'env:FIGMA_API_KEY' },
  ],
  plugins: ['figma-plugin'],
};

const specReview: MarketplaceExtensionSummary = {
  name: 'spec-review',
  versions: ['1.0.0'],
  latestVersion: '1.0.0',
  publisherId: 'metacraft',
  description: 'A plain review helper',
  privileged: false,
  contentAddress: 'blake3:ef01',
  skills: ['skills/spec.md'],
};

test('catalog renders each Extension with its declared capability + credential-scope review', () => {
  const markup = renderToStaticMarkup(
    React.createElement(MarketplaceCatalog, { extensions: [figma, specReview] }),
  );

  // Both Extensions appear.
  assert.match(markup, /data-extension-name="figma-wireframing"/);
  assert.match(markup, /data-extension-name="spec-review"/);
  assert.match(markup, /data-catalog-count="2"/);

  // The privileged Extension is flagged and its audit surface is surfaced.
  assert.match(markup, /data-extension-name="figma-wireframing"[^>]*data-privileged="true"/);
  assert.match(markup, /data-mcp-host="https:\/\/mcp\.figma\.com"/);
  assert.match(markup, /data-credential="figma-key"/);
  assert.match(markup, /data-credential-scope="figma:read"/);
  assert.match(markup, /data-credential-inject="env:FIGMA_API_KEY"/);
  assert.match(markup, /data-plugin="figma-plugin"/);
  assert.match(markup, /data-publisher="metacraft"/);

  // The plain Extension is not privileged and shows the no-capabilities notice.
  assert.match(markup, /data-extension-name="spec-review"[^>]*data-privileged="false"/);
  assert.match(markup, /data-no-capabilities/);
});

test('search query filters the catalog by name/description (case-insensitive)', () => {
  const markup = renderToStaticMarkup(
    React.createElement(MarketplaceCatalog, { extensions: [figma, specReview], query: 'FIGMA' }),
  );

  assert.match(markup, /data-extension-name="figma-wireframing"/);
  assert.doesNotMatch(markup, /data-extension-name="spec-review"/);
  assert.match(markup, /data-catalog-count="1"/);
});

test('a non-matching search shows the empty-result notice', () => {
  const markup = renderToStaticMarkup(
    React.createElement(MarketplaceCatalog, { extensions: [figma], query: 'nonexistent' }),
  );

  assert.match(markup, /data-empty-catalog/);
  assert.match(markup, /No Extensions match/);
  assert.doesNotMatch(markup, /data-catalog-count/);
});

test('an empty registry shows the no-Extensions-published notice', () => {
  const markup = renderToStaticMarkup(React.createElement(MarketplaceCatalog, { extensions: [] }));

  assert.match(markup, /data-empty-catalog/);
  assert.match(markup, /No Extensions are published in this registry yet/);
});
