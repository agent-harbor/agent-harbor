/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Anti-Detection Configuration and Browser Launch Config
 *
 * Centralizes anti-detection flags and browser configuration to bypass bot detection
 * mechanisms used by cloud-based AI services (Cloudflare, etc.).
 *
 * Design rationale:
 * - Cloud AI services use aggressive bot detection (Cloudflare CAPTCHA, fingerprinting)
 * - Headless browsers have different fingerprints that trigger detection
 * - Consistent anti-detection flags across all automation reduce false positives
 * - Centralization ensures all adapters use the same proven configuration
 *
 * References:
 * - scripts/verify-logins.ts (lines 167-174) - Original anti-detection flags
 * - docs/Browser-Automation-Development-Guide.md - Cloudflare CAPTCHA troubleshooting
 * - https://playwright.dev/docs/api/class-browsertype#browser-type-launch-persistent-context
 */

import type { BrowserContext, chromium as ChromiumType } from 'playwright';

/**
 * Anti-detection browser launch arguments
 *
 * These flags disable features that expose automation:
 * - AutomationControlled: Removes navigator.webdriver flag
 * - --enable-automation: Removed from default args (triggers bot detection)
 * - --no-first-run: Skips first-run experience dialogs
 * - --disable-infobars: Hides "Chrome is being controlled" banner
 *
 * Note: These are the minimal set of flags proven to work with
 * ChatGPT, Claude, Gemini, and Grok. More aggressive anti-detection
 * may be needed for other services.
 */
export const ANTI_DETECTION_ARGS = [
  '--disable-blink-features=AutomationControlled',
  '--disable-features=AutomationControlled',
  '--no-first-run',
  '--disable-infobars',
] as const;

/**
 * Arguments to remove from default Chromium launch args
 *
 * These default arguments expose the browser as being automated
 */
export const IGNORE_DEFAULT_ARGS = ['--enable-automation'] as const;

/**
 * Browser launch configuration options
 */
export interface BrowserLaunchConfig {
  /** Path to browser profile directory (persistent authentication) */
  profilePath: string;

  /** Run browser in headless mode (default: true, but may trigger bot detection) */
  headless?: boolean;

  /** Path to Chromium executable (optional, uses system default if not specified) */
  executablePath?: string;

  /** Navigation timeout in milliseconds (default: 60000) */
  timeout?: number;

  /** Additional custom args to append (merged with anti-detection args) */
  additionalArgs?: string[];
}

/**
 * Result of browser context creation
 */
export interface BrowserLaunchResult {
  /** Playwright BrowserContext instance */
  context: BrowserContext;

  /** Whether anti-detection flags were applied */
  antiDetectionEnabled: boolean;

  /** Actual headless mode used (may differ from requested if overridden) */
  actualHeadless: boolean;
}

/**
 * Create a browser launch configuration with anti-detection measures
 *
 * This function builds the configuration object for Playwright's
 * launchPersistentContext() with appropriate anti-detection flags.
 *
 * @param config - Browser launch configuration
 * @returns Configuration object ready for Playwright launch
 */
export function buildBrowserLaunchConfig(config: BrowserLaunchConfig) {
  const {
    profilePath,
    headless = true,
    executablePath,
    timeout = 60000,
    additionalArgs = [],
  } = config;

  // Merge anti-detection args with any additional args
  const allArgs = [...ANTI_DETECTION_ARGS, ...additionalArgs];

  return {
    // Authentication persistence
    userDataDir: profilePath,

    // Headless mode (visible mode recommended for first-time setup)
    headless,

    // Custom executable path (for Nix environments)
    executablePath,

    // Timeouts
    timeout,

    // Anti-detection: browser arguments
    args: allArgs,

    // Anti-detection: ignore default automation args
    ignoreDefaultArgs: [...IGNORE_DEFAULT_ARGS],
  };
}

/**
 * Launch a persistent browser context with anti-detection measures
 *
 * This is the recommended way to launch browsers for cloud service automation.
 * It handles:
 * - Persistent authentication via profile directory
 * - Anti-detection flags to bypass Cloudflare
 * - Configurable headless mode
 * - Custom executable path for Nix environments
 *
 * Usage:
 * ```typescript
 * const { context } = await launchPersistentBrowser(chromium, {
 *   profilePath: '/path/to/profile/browsers/chromium',
 *   headless: false, // Use visible mode for services with aggressive detection
 * });
 * ```
 *
 * @param chromium - Playwright chromium browser type
 * @param config - Browser launch configuration
 * @returns Browser context and metadata
 */
export async function launchPersistentBrowser(
  chromium: typeof ChromiumType,
  config: BrowserLaunchConfig,
): Promise<BrowserLaunchResult> {
  const launchConfig = buildBrowserLaunchConfig(config);

  const context = await chromium.launchPersistentContext(launchConfig.userDataDir, launchConfig);

  return {
    context,
    antiDetectionEnabled: true,
    actualHeadless: launchConfig.headless,
  };
}

/**
 * Services that require visible mode due to aggressive bot detection
 *
 * These services use Cloudflare CAPTCHA or similar mechanisms that
 * are more likely to trigger in headless mode. For these services,
 * visible mode is recommended during authentication and critical operations.
 *
 * Source: scripts/verify-logins.ts (line 46)
 */
export const SERVICES_REQUIRING_VISIBLE = ['ChatGPT', 'Claude', 'Gemini', 'Grok'] as const;

/**
 * Check if a service requires visible mode for reliable operation
 *
 * @param serviceName - Name of the service to check
 * @returns true if service has aggressive bot detection
 */
export function requiresVisibleMode(serviceName: string): boolean {
  return SERVICES_REQUIRING_VISIBLE.some(s => s.toLowerCase() === serviceName.toLowerCase());
}

/**
 * Recommended wait times after page load for JavaScript hydration
 *
 * Modern SPA frameworks need time to hydrate the page after initial load.
 * Services with Cloudflare challenges need additional time.
 *
 * These values are empirically determined from successful automation tests.
 *
 * Source: scripts/verify-logins.ts (lines 182-183)
 */
export const HYDRATION_WAIT_TIMES = {
  /** Services with Cloudflare challenges (ChatGPT, Claude, Gemini, Grok) */
  aggressive: 12000,

  /** Services with standard SPA hydration */
  standard: 8000,

  /** Minimum wait for any service */
  minimum: 5000,
} as const;

/**
 * Get recommended wait time for a service after page load
 *
 * @param serviceName - Name of the service
 * @returns Wait time in milliseconds
 */
export function getHydrationWaitTime(serviceName: string): number {
  return requiresVisibleMode(serviceName)
    ? HYDRATION_WAIT_TIMES.aggressive
    : HYDRATION_WAIT_TIMES.standard;
}
