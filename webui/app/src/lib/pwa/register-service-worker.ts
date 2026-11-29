/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Registers the WebUI's service worker (specs/Phone-PWA.md § The Service
 * Worker), which makes the hub-served WebUI an installable app.
 *
 * The worker is registered only where it belongs:
 * - in a secure context (HTTPS, or a loopback origin), since browsers expose
 *   service workers nowhere else
 *   (https://www.w3.org/TR/service-workers/#secure-context);
 * - not in the Electron desktop app, which loads the same bundle but is
 *   already an installed application and has no use for a web worker.
 *
 * A failed registration is reported and otherwise ignored: the WebUI works
 * without its worker, only not offline and not as an installed app.
 */

/** The worker's URL, at the origin's root so its scope is the whole app. */
export const SERVICE_WORKER_URL = '/sw.js';

/** What registration needs from the window; injectable for tests. */
export interface ServiceWorkerHost {
  isSecureContext: boolean;
  navigator: {
    serviceWorker?: { register(url: string, options?: RegistrationOptions): Promise<unknown> };
  };
  agentHarborConfig?: { isElectron?: boolean };
}

export type ServiceWorkerRegistrationOutcome =
  | 'registered'
  | 'unsupported'
  | 'insecure-context'
  | 'electron'
  | 'failed';

/**
 * Register the service worker if this window should have one.
 *
 * @param host the window (the default) or a test double
 * @param report where a failure is reported (the console by default)
 */
export async function registerServiceWorker(
  host: ServiceWorkerHost = globalThis as unknown as ServiceWorkerHost,
  report: (message: string, error: unknown) => void = (message, error) =>
    console.warn(message, error),
): Promise<ServiceWorkerRegistrationOutcome> {
  if (host.agentHarborConfig?.isElectron) return 'electron';
  if (!host.isSecureContext) return 'insecure-context';
  const container = host.navigator?.serviceWorker;
  if (!container) return 'unsupported';
  try {
    await container.register(SERVICE_WORKER_URL, { scope: '/' });
    return 'registered';
  } catch (error) {
    report('The service worker could not be registered; the app works without it.', error);
    return 'failed';
  }
}
