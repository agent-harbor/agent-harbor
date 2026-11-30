/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for registerServiceWorker (specs/Phone-PWA.md § The Service
 * Worker).
 *
 * Mock justification: the window is a hand-written double of the three
 * members registration reads. jsdom has no service worker container, and
 * whether a real browser registers and runs the worker is what the
 * phone-pwa Playwright suite tests against a real hub.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  SERVICE_WORKER_URL,
  registerServiceWorker,
  type ServiceWorkerHost,
} from '../register-service-worker';

function host(overrides: Partial<ServiceWorkerHost> = {}) {
  const register = vi.fn(async () => ({}));
  const value: ServiceWorkerHost = {
    isSecureContext: true,
    navigator: { serviceWorker: { register } },
    ...overrides,
  };
  return { value, register };
}

describe('registerServiceWorker', () => {
  it('registers the worker at the root with the whole app as its scope', async () => {
    const { value, register } = host();
    await expect(registerServiceWorker(value)).resolves.toBe('registered');
    expect(register).toHaveBeenCalledWith(SERVICE_WORKER_URL, { scope: '/' });
    expect(SERVICE_WORKER_URL).toBe('/sw.js');
  });

  it('does not register in the Electron desktop app', async () => {
    const { value, register } = host({ agentHarborConfig: { isElectron: true } });
    await expect(registerServiceWorker(value)).resolves.toBe('electron');
    expect(register).not.toHaveBeenCalled();
  });

  it('does not register outside a secure context', async () => {
    const { value, register } = host({ isSecureContext: false });
    await expect(registerServiceWorker(value)).resolves.toBe('insecure-context');
    expect(register).not.toHaveBeenCalled();
  });

  it('reports a browser without service workers as unsupported', async () => {
    const { value } = host({ navigator: {} });
    await expect(registerServiceWorker(value)).resolves.toBe('unsupported');
  });

  it('reports a failed registration and does not throw', async () => {
    const failure = new Error('SecurityError');
    const value: ServiceWorkerHost = {
      isSecureContext: true,
      navigator: { serviceWorker: { register: async () => Promise.reject(failure) } },
    };
    const report = vi.fn();
    await expect(registerServiceWorker(value, report)).resolves.toBe('failed');
    expect(report).toHaveBeenCalledWith(expect.any(String), failure);
  });
});
