/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export const DEFAULT_API_TARGET = 'http://localhost:3001';

export type ApiTargetEnv = Record<string, string | undefined>;

export function resolveServerApiTarget(env?: ApiTargetEnv): string {
  const currentEnv = env ?? (typeof process !== 'undefined' ? process.env : {});
  const configuredTarget =
    currentEnv['API_SERVER_URL']?.trim() || currentEnv['SSR_SERVER_URL']?.trim();

  return trimTrailingSlash(configuredTarget || DEFAULT_API_TARGET);
}

function trimTrailingSlash(url: string): string {
  return url.replace(/\/+$/, '');
}
