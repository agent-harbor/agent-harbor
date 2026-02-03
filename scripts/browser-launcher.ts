#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Browser Launcher Utility
 *
 * Centralized browser launching logic for Playwright scripts.
 * Eliminates code duplication across 12+ scripts that need to launch browsers.
 *
 * Features:
 * - Profile-based browser contexts (persistent sessions)
 * - Wayland compositor auto-detection
 * - Configurable headless/headful mode
 * - Viewport customization
 * - Anti-automation detection flags
 *
 * Usage:
 *   import { BrowserLauncher } from './browser-launcher.js';
 *
 *   const context = await BrowserLauncher.launch({
 *     profileName: 'zahary',
 *     headless: false,
 *   });
 */

import { chromium, type BrowserContext } from 'playwright';
import { getProfilePath } from './agent-browser-profiles.js';
import { execSync } from 'child_process';

/**
 * Options for launching a browser
 */
export interface BrowserLaunchOptions {
  /** Profile name to use (default: from AGENT_BROWSER_PROFILE or "default") */
  profileName?: string;

  /** Run headless (default: true) */
  headless?: boolean;

  /** Viewport size (default: { width: 1280, height: 720 }) */
  viewport?: { width: number; height: number };

  /** Launch timeout in milliseconds (default: 60000) */
  timeout?: number;
}

/**
 * BrowserLauncher - Centralized browser launching
 *
 * Provides a single, reusable method for launching Playwright browser contexts
 * with profile support, Wayland detection, and anti-automation flags.
 */
// eslint-disable-next-line @typescript-eslint/no-extraneous-class
export class BrowserLauncher {
  /**
   * Launch a browser context with the specified options
   *
   * @param options - Browser launch configuration
   * @returns A Playwright BrowserContext
   * @throws Error if PLAYWRIGHT_CHROMIUM_EXECUTABLE is not set
   */
  static async launch(options: BrowserLaunchOptions = {}): Promise<BrowserContext> {
    // Get profile path
    const profilePath = getProfilePath(options.profileName);

    // Get chromium executable path (set by Nix flake)
    const chromiumPath = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
    if (!chromiumPath) {
      throw new Error(
        'PLAYWRIGHT_CHROMIUM_EXECUTABLE not set. ' +
          'Make sure you are running in the Nix dev shell or set this environment variable.',
      );
    }

    // Configure Wayland compositor if needed
    this.configurePersistentCompositor();

    // Launch persistent context
    const context = await chromium.launchPersistentContext(profilePath, {
      headless: options.headless ?? true,
      executablePath: chromiumPath,
      timeout: options.timeout ?? 60000,
      viewport: options.viewport ?? { width: 1280, height: 720 },
      args: [
        // Disable automation detection
        '--disable-blink-features=AutomationControlled',
        '--disable-features=AutomationControlled',
      ],
    });

    return context;
  }

  /**
   * Configure Wayland compositor environment if available
   *
   * Auto-detects Wayland display sockets and configures the environment
   * for headless browser operation on Wayland compositors.
   *
   * This is a simplified version suitable for most use cases. For more
   * sophisticated compositor management (PID tracking, socket files, etc.),
   * see scripts/download-chats.ts.
   */
  private static configurePersistentCompositor(): void {
    // Check if running on Wayland
    if (process.env.WAYLAND_DISPLAY && !process.env.QT_QPA_PLATFORM) {
      try {
        // Find Wayland sockets in /run/user/*/wayland-*
        const output = execSync('ls -t /run/user/*/wayland-* 2>/dev/null || true', {
          encoding: 'utf-8',
        }).trim();

        const sockets = output.split('\n').filter(s => s.includes('wayland-'));

        if (sockets.length > 0) {
          const match = sockets[0].match(/wayland-(\d+)/);
          if (match) {
            console.log(
              `[browser-launcher] Auto-detected persistent compositor: wayland-${match[1]}`,
            );
          }
        }
      } catch {
        // Ignore errors - not critical if compositor detection fails
        // The browser will fall back to other display methods
      }
    }
  }
}
