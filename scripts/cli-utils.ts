#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * CLI Utilities
 *
 * Shared command-line argument parsing utilities for scripts.
 * Eliminates code duplication across multiple scripts that parse similar arguments.
 *
 * Features:
 * - Profile name extraction (--profile flag or AGENT_BROWSER_PROFILE env var)
 * - Service name parsing
 * - URL extraction
 * - Boolean flag checking
 * - Argument filtering
 *
 * Usage:
 *   import { CliUtils } from './cli-utils.js';
 *
 *   const profile = CliUtils.getProfile();
 *   const service = CliUtils.getService();
 *   const url = CliUtils.getChatUrl();
 */

import { getDefaultProfileName } from './agent-browser-profiles.js';

/**
 * CliUtils - Shared CLI argument parsing
 *
 * Provides a consistent way to parse command-line arguments across all scripts.
 */
// eslint-disable-next-line @typescript-eslint/no-extraneous-class
export class CliUtils {
  /**
   * Get value of a named argument
   *
   * @param name - Argument name (e.g., "--profile")
   * @param argv - Command line arguments (default: process.argv)
   * @returns Argument value or undefined if not found
   *
   * @example
   * // Command: script.ts --profile zahary
   * CliUtils.getArg('--profile'); // Returns: 'zahary'
   */
  static getArg(name: string, argv: string[] = process.argv): string | undefined {
    const index = argv.indexOf(name);
    if (index !== -1 && index + 1 < argv.length) {
      const value = argv[index + 1];
      // Don't treat other flags as values
      if (!value.startsWith('-')) {
        return value;
      }
    }
    return undefined;
  }

  /**
   * Check if a flag is present
   *
   * @param name - Flag name (e.g., "--visible", "--no-canvas")
   * @param argv - Command line arguments (default: process.argv)
   * @returns True if flag is present
   *
   * @example
   * // Command: script.ts --visible --no-canvas
   * CliUtils.hasArg('--visible'); // Returns: true
   * CliUtils.hasArg('--headless'); // Returns: false
   */
  static hasArg(name: string, argv: string[] = process.argv): boolean {
    return argv.includes(name);
  }

  /**
   * Get profile name from --profile flag or AGENT_BROWSER_PROFILE env var
   *
   * @param argv - Command line arguments (default: process.argv)
   * @returns Profile name
   *
   * @example
   * // With env: AGENT_BROWSER_PROFILE=zahary
   * CliUtils.getProfile(); // Returns: 'zahary'
   *
   * // With arg: script.ts --profile metacraft
   * CliUtils.getProfile(); // Returns: 'metacraft'
   */
  static getProfile(argv: string[] = process.argv): string {
    const profileFromArg = this.getArg('--profile', argv);
    if (profileFromArg) {
      return profileFromArg;
    }
    return getDefaultProfileName();
  }

  /**
   * Get service name from arguments
   *
   * Looks for service name as the first non-flag argument.
   * Valid services: chatgpt, claude, gemini, grok, deepseek, kimi, chatzai
   *
   * @param argv - Command line arguments (default: process.argv.slice(2))
   * @returns Service name or undefined if not found
   *
   * @example
   * // Command: script.ts chatgpt https://...
   * CliUtils.getService(); // Returns: 'chatgpt'
   */
  static getService(argv: string[] = process.argv.slice(2)): string | undefined {
    const validServices = ['chatgpt', 'claude', 'gemini', 'grok', 'deepseek', 'kimi', 'chatzai'];

    for (const arg of argv) {
      if (!arg.startsWith('-')) {
        const lowerArg = arg.toLowerCase();
        if (validServices.includes(lowerArg)) {
          return lowerArg;
        }
      }
    }
    return undefined;
  }

  /**
   * Get chat URL from arguments
   *
   * Looks for URL as the first non-flag, non-service argument.
   *
   * @param argv - Command line arguments (default: process.argv.slice(2))
   * @returns Chat URL or undefined if not found
   *
   * @example
   * // Command: script.ts chatgpt https://chatgpt.com/c/abc123
   * CliUtils.getChatUrl(); // Returns: 'https://chatgpt.com/c/abc123'
   */
  static getChatUrl(argv: string[] = process.argv.slice(2)): string | undefined {
    const validServices = ['chatgpt', 'claude', 'gemini', 'grok', 'deepseek', 'kimi', 'chatzai'];

    for (const arg of argv) {
      if (!arg.startsWith('-')) {
        const lowerArg = arg.toLowerCase();
        // Skip if it's a service name
        if (validServices.includes(lowerArg)) {
          continue;
        }
        // Check if it looks like a URL
        if (arg.includes('://') || arg.startsWith('http')) {
          return arg;
        }
      }
    }
    return undefined;
  }

  /**
   * Get remaining arguments after removing known flags
   *
   * Removes --profile <value> and returns all other arguments.
   * Useful for passing remaining args to other tools.
   *
   * @param argv - Command line arguments (default: process.argv.slice(2))
   * @returns Filtered array of arguments
   *
   * @example
   * // Command: script.ts --profile zahary chatgpt https://... --visible
   * CliUtils.remaining(); // Returns: ['chatgpt', 'https://...', '--visible']
   */
  static remaining(argv: string[] = process.argv.slice(2)): string[] {
    const result = [...argv];
    const profileIndex = result.indexOf('--profile');
    if (profileIndex !== -1 && profileIndex + 1 < result.length) {
      result.splice(profileIndex, 2);
    }
    return result;
  }
}
