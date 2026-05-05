// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, it, expect } from 'vitest';
import { defaultAcpAgentCmd, defaultApiBaseUrl } from '../src/api-url.js';

describe('defaultApiBaseUrl', () => {
  it('uses AH_API_URL when explicitly configured', () => {
    expect(
      defaultApiBaseUrl({
        AH_API_URL: 'http://127.0.0.1:9000/api/v1',
        AH_SERVER_PORT: '8081',
      }),
    ).toBe('http://127.0.0.1:9000/api/v1');
  });

  it('derives the API URL from AH_SERVER_PORT when AH_API_URL is absent', () => {
    expect(defaultApiBaseUrl({ AH_SERVER_PORT: '54285' })).toBe('http://127.0.0.1:54285/api/v1');
  });

  it('falls back to the development server URL when no environment is configured', () => {
    expect(defaultApiBaseUrl({})).toBe('http://localhost:8080/api/v1');
  });
});

describe('defaultAcpAgentCmd', () => {
  it('uses AH_ACP_AGENT_CMD when configured', () => {
    expect(
      defaultAcpAgentCmd({
        AH_ACP_AGENT_CMD: 'mock-agent --scenario scenario.yaml',
      }),
    ).toBe('mock-agent --scenario scenario.yaml');
  });

  it('treats empty AH_ACP_AGENT_CMD as absent', () => {
    expect(defaultAcpAgentCmd({ AH_ACP_AGENT_CMD: '   ' })).toBeUndefined();
  });
});
