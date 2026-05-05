// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

const FALLBACK_API_BASE_URL = 'http://localhost:8080/api/v1';

export function defaultApiBaseUrl(env: NodeJS.ProcessEnv = process.env): string {
  const explicitApiUrl = env['AH_API_URL']?.trim();
  if (explicitApiUrl) {
    return explicitApiUrl;
  }

  const serverPort = env['AH_SERVER_PORT']?.trim();
  if (serverPort) {
    return `http://127.0.0.1:${serverPort}/api/v1`;
  }

  return FALLBACK_API_BASE_URL;
}

export function defaultAcpAgentCmd(env: NodeJS.ProcessEnv = process.env): string | undefined {
  const acpAgentCmd = env['AH_ACP_AGENT_CMD']?.trim();
  return acpAgentCmd || undefined;
}
