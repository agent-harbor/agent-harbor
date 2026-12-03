/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Marketplace catalog types for the browse page. These mirror the
 * `@agent-harbor/rest-client` contract types `MarketplaceBrowseResponse` /
 * `MarketplaceExtensionSummary` (which in turn mirror the Rust contract in
 * `crates/ah-rest-api-contract/src/types.rs`). They are re-declared locally so
 * this static-export marketing app does not take a workspace dependency on the
 * client library (the `browseMarketplace` client method is exercised in the
 * rest-client Vitest suite); the browse page fetches the same
 * `GET /api/v1/marketplace/extensions` endpoint directly.
 */

/** One MCP server an Extension contributes — the network-egress audit surface. */
export interface ExtensionMcpServerInfo {
  name: string;
  transport: string;
  url?: string;
  command?: string;
}

/** One credential an Extension requires — the secret-access audit surface. */
export interface ExtensionCredentialInfo {
  name: string;
  kind: string;
  scopes?: string[];
  injectAs?: string;
}

/** A single published Extension summarized for the browse/catalog surface. */
export interface MarketplaceExtensionSummary {
  name: string;
  versions?: string[];
  latestVersion: string;
  publisherId: string;
  description: string;
  privileged: boolean;
  contentAddress: string;
  skills?: string[];
  mcpServers?: ExtensionMcpServerInfo[];
  credentials?: ExtensionCredentialInfo[];
  plugins?: string[];
}

/** Response for `GET /api/v1/marketplace/extensions`. */
export interface MarketplaceBrowseResponse {
  registry: string;
  extensions?: MarketplaceExtensionSummary[];
}
