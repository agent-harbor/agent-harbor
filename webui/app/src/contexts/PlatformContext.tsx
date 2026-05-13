/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Platform Context
 *
 * Provides platform capability information to the WebUI.
 * Fetches from /api/v1/platform/capabilities and exposes a usePlatform() hook.
 * In case of fetch error (e.g., endpoint doesn't exist in local mode),
 * defaults to all-false capabilities.
 */

import { createContext, createSignal, onMount, useContext, type JSX } from 'solid-js';

/**
 * Platform capabilities as returned by the server.
 */
export interface PlatformCapabilities {
  mode: 'local' | 'self_hosted' | 'hosted';
  auth: boolean;
  billing: boolean;
  teams: boolean;
  managedExecutors: boolean;
  pdfExport: boolean;
}

/**
 * Default capabilities (local/OSS mode — all features disabled).
 */
const DEFAULT_CAPABILITIES: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

interface PlatformContextValue {
  capabilities: () => PlatformCapabilities;
  loading: () => boolean;
}

const PlatformContext = createContext<PlatformContextValue>({
  capabilities: () => DEFAULT_CAPABILITIES,
  loading: () => false,
});

async function fetchCapabilities(): Promise<PlatformCapabilities> {
  try {
    const response = await fetch('/api/v1/platform/capabilities');
    if (!response.ok) {
      return DEFAULT_CAPABILITIES;
    }
    return {
      ...DEFAULT_CAPABILITIES,
      ...((await response.json()) as Partial<PlatformCapabilities>),
    };
  } catch {
    // Endpoint may not exist in older/local deployments
    return DEFAULT_CAPABILITIES;
  }
}

export function PlatformProvider(props: { children: JSX.Element }) {
  const [capabilities, setCapabilities] = createSignal<PlatformCapabilities>(DEFAULT_CAPABILITIES);
  const [loading, setLoading] = createSignal(true);

  onMount(async () => {
    setLoading(true);
    setCapabilities(await fetchCapabilities());
    setLoading(false);
  });

  const value: PlatformContextValue = {
    capabilities,
    loading,
  };

  return <PlatformContext.Provider value={value}>{props.children}</PlatformContext.Provider>;
}

/**
 * Hook to access platform capabilities.
 */
export function usePlatform(): PlatformContextValue {
  return useContext(PlatformContext);
}
