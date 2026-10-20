#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Agent Browser Profiles Utilities
 *
 * Implements the Agent Browser Profiles specification for discovering and managing
 * shared browser profiles used by automated agents.
 *
 * Specification: specs/Agent-Browsers/Agent-Browser-Profiles.md
 *
 * Key features:
 * - OS-specific base directory detection (macOS, Linux, Windows)
 * - Environment variable overrides (AGENT_BROWSER_PROFILES_DIR, AGENT_BROWSER_PROFILE)
 * - Profile metadata reading and writing
 * - Login expectation discovery
 *
 * References:
 * - Agent Browser Profiles spec: specs/Agent-Browsers/Agent-Browser-Profiles.md
 */

import * as os from 'os';
import * as path from 'path';
import * as fs from 'fs';

/**
 * Get the agent browser profiles base directory following the Agent Browser Profiles spec
 *
 * Priority:
 * 1. AGENT_BROWSER_PROFILES_DIR environment variable (override)
 * 2. OS-specific defaults:
 *    - macOS: $HOME/Library/Application Support/agent-browser-profiles
 *    - Linux: $XDG_DATA_HOME/agent-browser-profiles or $HOME/.local/share/agent-browser-profiles
 *    - Windows: %APPDATA%\agent-browser-profiles
 *
 * @returns Absolute path to the profiles base directory
 */
export function getProfilesBaseDir(): string {
  // Check for environment variable override
  if (process.env.AGENT_BROWSER_PROFILES_DIR) {
    return process.env.AGENT_BROWSER_PROFILES_DIR;
  }

  const platform = os.platform();
  const homeDir = os.homedir();

  switch (platform) {
    case 'darwin': // macOS
      return path.join(homeDir, 'Library', 'Application Support', 'agent-browser-profiles');

    case 'win32': // Windows
      return path.join(
        process.env.APPDATA || path.join(homeDir, 'AppData', 'Roaming'),
        'agent-browser-profiles',
      );

    default: // Linux and others
      return path.join(
        process.env.XDG_DATA_HOME || path.join(homeDir, '.local', 'share'),
        'agent-browser-profiles',
      );
  }
}

/**
 * Get the default profile name
 *
 * Priority:
 * 1. AGENT_BROWSER_PROFILE environment variable
 * 2. Default: "default"
 *
 * @returns Profile name to use
 */
export function getDefaultProfileName(): string {
  return process.env.AGENT_BROWSER_PROFILE || 'default';
}

/**
 * Get the path to a profile's browser data directory
 *
 * @param profileName - Name of the profile (default: from AGENT_BROWSER_PROFILE or "default")
 * @param browser - Browser type (default: "chromium")
 * @returns Absolute path to the browser profile directory
 */
export function getProfilePath(
  profileName?: string,
  browser: 'chromium' | 'firefox' | 'webkit' = 'chromium',
): string {
  const baseDir = getProfilesBaseDir();
  const profile = profileName || getDefaultProfileName();
  return path.join(baseDir, profile, 'browsers', browser);
}

/**
 * Profile metadata schema (version 1)
 * Based on Agent Browser Profiles specification
 */
export interface ProfileMetadata {
  schemaVersion: 1;
  profileName: string;
  description?: string;
  createdAt: string; // RFC3339
  updatedAt: string; // RFC3339
  createdBy: [string, string]; // [app-name, version]
  loginExpectations?: Array<{
    origins: string[];
    username: string;
    [key: string]: any; // Application-specific fields allowed
  }>;
}

/**
 * Read profile metadata
 *
 * @param profileName - Name of the profile
 * @returns Profile metadata or undefined if not found
 */
export function readProfileMetadata(profileName: string): ProfileMetadata | undefined {
  const baseDir = getProfilesBaseDir();
  const metadataPath = path.join(baseDir, profileName, 'metadata.json');

  try {
    if (!fs.existsSync(metadataPath)) {
      return undefined;
    }

    const content = fs.readFileSync(metadataPath, 'utf-8');
    return JSON.parse(content) as ProfileMetadata;
  } catch (error) {
    console.error(`Failed to read profile metadata for ${profileName}:`, error);
    return undefined;
  }
}

/**
 * Write profile metadata
 *
 * @param profileName - Name of the profile
 * @param metadata - Profile metadata to write
 */
export function writeProfileMetadata(profileName: string, metadata: ProfileMetadata): void {
  const baseDir = getProfilesBaseDir();
  const profileDir = path.join(baseDir, profileName);
  const metadataPath = path.join(profileDir, 'metadata.json');

  // Create profile directory if it doesn't exist
  if (!fs.existsSync(profileDir)) {
    fs.mkdirSync(profileDir, { recursive: true });
  }

  // Write metadata
  fs.writeFileSync(metadataPath, JSON.stringify(metadata, null, 2), 'utf-8');
}

/**
 * Find profiles that match login expectations for a given origin
 *
 * @param origin - Origin to match (e.g., "https://chatgpt.com")
 * @param username - Optional username to match
 * @returns Array of profile names that match
 */
export function findProfilesForOrigin(origin: string, username?: string): string[] {
  const baseDir = getProfilesBaseDir();

  if (!fs.existsSync(baseDir)) {
    return [];
  }

  const profiles: string[] = [];
  const entries = fs.readdirSync(baseDir, { withFileTypes: true });

  for (const entry of entries) {
    if (!entry.isDirectory()) {
      continue;
    }

    const metadata = readProfileMetadata(entry.name);
    if (!metadata?.loginExpectations) {
      continue;
    }

    for (const expectation of metadata.loginExpectations) {
      if (expectation.origins.includes(origin)) {
        if (!username || expectation.username === username) {
          profiles.push(entry.name);
          break;
        }
      }
    }
  }

  return profiles;
}

/**
 * Validate profile name according to spec
 *
 * Profile names are lowercase slugs that may contain `@` and `.`, so a profile
 * can be named after an account email (`alice.example@example.test`), and never
 * contain `..`. The grammar is owned by `PROFILE_NAME_PATTERN` in
 * crates/agent-browser-profiles/src/lib.rs; a test there keeps this copy equal.
 *
 * @param name - Profile name to validate
 * @returns True if valid, false otherwise
 */
export function isValidProfileName(name: string): boolean {
  return /^[a-z0-9][a-z0-9-_@.]{0,62}$/.test(name) && !name.includes('..');
}

/**
 * Parse profile name from command line arguments
 *
 * Looks for --profile <name> in argv and returns the name.
 * Falls back to getDefaultProfileName() if not provided.
 *
 * @param argv - Command line arguments (default: process.argv)
 * @returns Profile name to use
 */
export function parseProfileFromArgs(argv: string[] = process.argv): string {
  const profileIndex = argv.indexOf('--profile');
  if (profileIndex !== -1 && profileIndex + 1 < argv.length) {
    const profileName = argv[profileIndex + 1];
    if (!profileName.startsWith('-')) {
      return profileName;
    }
  }
  return getDefaultProfileName();
}

/**
 * Remove --profile argument from argv
 *
 * Returns a new array with --profile and its value removed.
 * Useful for passing remaining args to other tools.
 *
 * @param argv - Command line arguments
 * @returns Filtered argv without --profile
 */
export function removeProfileFromArgs(argv: string[]): string[] {
  const result = [...argv];
  const profileIndex = result.indexOf('--profile');
  if (profileIndex !== -1 && profileIndex + 1 < result.length) {
    result.splice(profileIndex, 2);
  }
  return result;
}
