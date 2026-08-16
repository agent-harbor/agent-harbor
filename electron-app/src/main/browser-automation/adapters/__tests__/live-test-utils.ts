/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live test utilities for browser automation adapters.
 * Provides shared functionality for testing adapters against real third-party websites.
 *
 * These utilities handle:
 * - Browser profile loading from ~/.local/share/agent-browser-profiles/
 * - Anti-detection configuration to bypass Cloudflare CAPTCHA
 * - Graceful test skipping when profiles are missing or in CI environments
 *
 * @see docs/Browser-Automation-Development-Guide.md for development workflow
 * @see specs/Public/Cloud-Automation.status.md for milestone details (M-Live-*)
 */

import { chromium, type BrowserContext, type Page } from 'playwright';
import * as path from 'path';
import * as os from 'os';
import * as fs from 'fs';
import { execSync } from 'child_process';

/**
 * Context object returned by createLiveTestContext.
 * Contains the browser context, page, and profile path for a live test session.
 */
export interface LiveTestContext {
  /** Playwright browser context with loaded profile */
  browser: BrowserContext;
  /** Default page in the browser context */
  page: Page;
  /** Absolute path to the chromium profile directory */
  profilePath: string;
  /** Temporary copied profile directory used for this test run */
  tempProfilePath?: string;
}

/**
 * Options for creating a live test context.
 */
export interface LiveTestContextOptions {
  /**
   * Whether to run in headless mode.
   * Default: false (visible mode is recommended for development as it triggers less bot detection)
   */
  headless?: boolean;
  /**
   * Navigation timeout in milliseconds.
   * Default: 30000 (30 seconds)
   */
  timeout?: number;
  /**
   * Custom profile name to use instead of the default profile.
   * Default: 'default' (matches the Playwright MCP server profile)
   */
  profileName?: string;
  /**
   * Whether to launch from an isolated temporary copy of the profile.
   * Default: true, which avoids Chrome singleton locks from the real profile.
   */
  isolateProfile?: boolean;
}

/**
 * Base directory for agent browser profiles.
 * Platform-specific:
 * - Linux: ~/.local/share/agent-browser-profiles
 * - macOS: ~/Library/Application Support/agent-browser-profiles
 * - Windows: %APPDATA%/agent-browser-profiles
 */
const PROFILES_BASE = getProfilesBaseDir();

/**
 * Default profile name for consolidated development profile.
 * Contains authenticated sessions for all services (ChatGPT, Claude, Gemini, Grok, GitHub).
 * This should match the profile used by the Playwright MCP server for consistency.
 *
 * Can be overridden via AGENT_BROWSER_PROFILE environment variable.
 */
const DEFAULT_PROFILE_NAME = process.env.AGENT_BROWSER_PROFILE || 'default';

/**
 * Environment variable to skip live tests (useful for CI).
 */
const SKIP_LIVE_TESTS_ENV = 'SKIP_LIVE_TESTS';

/**
 * The variable a caller sets to say "yes, drive my real, logged-in accounts".
 *
 * These tests are not mocked and cannot be: they exist to check the real chat
 * UIs, so they open a real browser on the developer's authenticated profile and
 * submit real prompts — spending real quota on a real (often paid) plan. That
 * has to be something the caller ASKS for.
 *
 * The gate used to be opt-OUT (`SKIP_LIVE_TESTS`), which is the wrong polarity:
 * `playwright test` with no arguments runs every project, the `live` project
 * re-enables the files the global config ignores, and the only backstop left
 * was "does this developer happen to have a profile?" — which is true for
 * exactly the developers whose accounts would be spent. `SKIP_LIVE_TESTS` is
 * still honoured so existing scripts keep working; it simply no longer has to
 * be remembered.
 */
const RUN_LIVE_TESTS_ENV = 'AH_RUN_LIVE_BROWSER_TESTS';

/** Whether the caller explicitly opted in to driving real accounts. */
function liveTestsOptedIn(): boolean {
  const value = process.env[RUN_LIVE_TESTS_ENV];
  return value === 'true' || value === '1';
}

/**
 * Environment variable to force headless mode.
 * @deprecated Use LIVE_TESTS_MODE instead
 */
const HEADLESS_ENV = 'LIVE_TESTS_HEADLESS';

/**
 * Environment variable to control display mode.
 * Values:
 * - 'headless': Playwright headless mode (no display needed)
 * - 'visible': Playwright visible mode (uses current DISPLAY/WAYLAND_DISPLAY)
 * - 'nested': Same as 'visible' but assumes running in nested compositor (via wayland-run-test.sh)
 *
 * Default: 'visible' for local development, respects LIVE_TESTS_HEADLESS for backwards compat
 */
const MODE_ENV = 'LIVE_TESTS_MODE';

/**
 * Environment variable to skip write/mutating tests (prompt submission, etc).
 * When set to 'true' or '1', only read-only tests run (login detection, UI inspection).
 * This is useful for initial validation without modifying service state.
 */
const READONLY_ENV = 'LIVE_TESTS_READONLY';

/**
 * Environment variable set when running under a managed compositor.
 * Set by live-test-compositor.sh to indicate the compositor is externally managed.
 */
const COMPOSITOR_MANAGED_ENV = 'LIVE_TESTS_COMPOSITOR_MANAGED';

/**
 * State directory name for persistent compositor (relative to git worktree root).
 */
const COMPOSITOR_STATE_DIR = '.live-test-compositor';

/**
 * Anti-detection arguments for Chromium.
 * These flags help bypass Cloudflare bot detection.
 *
 * @see https://github.com/nickvdyck/playwright-extra/issues/68
 * @see docs/Browser-Automation-Development-Guide.md
 */
const ANTI_DETECTION_ARGS = [
  // Disable automation-related Blink features
  '--disable-blink-features=AutomationControlled',
  // Disable automation-related Chrome features
  '--disable-features=AutomationControlled',
  // Skip first-run dialogs
  '--no-first-run',
  // Hide "Chrome is being controlled by automated test software" infobar
  '--disable-infobars',
];

/**
 * Default arguments that Playwright adds which should be removed for anti-detection.
 */
const IGNORED_DEFAULT_ARGS = ['--enable-automation'];

/**
 * Get the base directory for agent browser profiles based on platform.
 * Follows Agent Browser Profiles specification.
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
function getProfilesBaseDir(): string {
  // Check for environment variable override
  if (process.env.AGENT_BROWSER_PROFILES_DIR) {
    return process.env.AGENT_BROWSER_PROFILES_DIR;
  }

  const platform = os.platform();
  const home = os.homedir();

  if (platform === 'darwin') {
    return path.join(home, 'Library', 'Application Support', 'agent-browser-profiles');
  } else if (platform === 'win32') {
    return path.join(
      process.env.APPDATA || path.join(home, 'AppData', 'Roaming'),
      'agent-browser-profiles',
    );
  } else {
    // Linux and other Unix-like systems
    return path.join(
      process.env.XDG_DATA_HOME || path.join(home, '.local', 'share'),
      'agent-browser-profiles',
    );
  }
}

/**
 * Get the path to the Chromium executable.
 * Uses CHROMIUM_PATH environment variable if set, otherwise falls back to `which chromium`.
 *
 * This ensures we use the system Chromium (from Nix or system package) rather than
 * Playwright's bundled browser, which may have different fingerprints.
 *
 * @returns Absolute path to the Chromium executable
 * @throws Error if Chromium is not found
 */
function getChromiumPath(): string {
  if (process.env.CHROMIUM_PATH) {
    return process.env.CHROMIUM_PATH;
  }

  try {
    return execSync('which chromium', { encoding: 'utf-8' }).trim();
  } catch {
    // Try 'chromium-browser' as fallback (common on Debian/Ubuntu)
    try {
      return execSync('which chromium-browser', { encoding: 'utf-8' }).trim();
    } catch {
      throw new Error(
        'Chromium not found. Set CHROMIUM_PATH environment variable or ensure chromium is in PATH.',
      );
    }
  }
}

/**
 * Copy a browser profile into a temporary directory for isolated test runs.
 * This avoids Chrome singleton locks when the source profile is already open.
 *
 * @param sourceProfilePath - Absolute path to the source browser profile
 * @returns Absolute path to the temporary copied profile
 */
function createIsolatedProfileCopy(sourceProfilePath: string): string {
  const tempProfilePath = fs.mkdtempSync(path.join(os.tmpdir(), 'agent-harbor-live-profile-'));
  const ignoredEntries = new Set([
    'SingletonCookie',
    'SingletonLock',
    'SingletonSocket',
    'lockfile',
    'DevToolsActivePort',
  ]);

  fs.cpSync(sourceProfilePath, tempProfilePath, {
    recursive: true,
    filter: sourcePath => {
      const entryName = path.basename(sourcePath);
      if (ignoredEntries.has(entryName)) {
        return false;
      }
      if (entryName.startsWith('Singleton')) {
        return false;
      }
      return true;
    },
  });

  return tempProfilePath;
}

/**
 * Get the git worktree root directory.
 * Used for workspace-specific compositor detection.
 *
 * @returns Absolute path to git worktree root, or current directory if not in a git repo
 */
function getGitWorktreeRoot(): string {
  try {
    return execSync('git rev-parse --show-toplevel', { encoding: 'utf-8' }).trim();
  } catch {
    return process.cwd();
  }
}

/**
 * Get the compositor state directory for this workspace.
 *
 * @returns Absolute path to .live-test-compositor directory
 */
function getCompositorStateDir(): string {
  return path.join(getGitWorktreeRoot(), COMPOSITOR_STATE_DIR);
}

/**
 * Check if a persistent compositor is running for this workspace.
 * Reads the PID file and verifies the process is still alive.
 *
 * @returns true if compositor is running, false otherwise
 */
export function isPersistentCompositorRunning(): boolean {
  const pidFile = path.join(getCompositorStateDir(), 'compositor.pid');

  if (!fs.existsSync(pidFile)) {
    return false;
  }

  try {
    const pid = parseInt(fs.readFileSync(pidFile, 'utf-8').trim(), 10);
    // Check if process exists (kill with signal 0 doesn't actually kill)
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

/**
 * Get the WAYLAND_DISPLAY for the persistent compositor.
 * Returns the socket name if compositor is running, null otherwise.
 *
 * @returns Socket name (e.g., 'wayland-0') or null
 */
export function getPersistentCompositorSocket(): string | null {
  if (!isPersistentCompositorRunning()) {
    return null;
  }

  const socketFile = path.join(getCompositorStateDir(), 'socket');
  if (!fs.existsSync(socketFile)) {
    return null;
  }

  try {
    return fs.readFileSync(socketFile, 'utf-8').trim();
  } catch {
    return null;
  }
}

/**
 * Configure the environment to use the persistent compositor if available.
 * This should be called before creating browser contexts.
 *
 * Sets WAYLAND_DISPLAY and LIVE_TESTS_MODE if a compositor is detected.
 *
 * @returns true if compositor was detected and configured, false otherwise
 */
export function configurePersistentCompositor(): boolean {
  // Already configured externally (e.g., via eval "$(./scripts/live-test-compositor.sh env)")
  if (process.env[COMPOSITOR_MANAGED_ENV] === '1') {
    return true;
  }

  const socket = getPersistentCompositorSocket();
  if (socket) {
    process.env.WAYLAND_DISPLAY = socket;
    process.env[MODE_ENV] = 'nested';
    console.log(`[live-test] Auto-detected persistent compositor: ${socket}`);
    return true;
  }

  return false;
}

/**
 * Get the profile path for the development browser profile.
 *
 * @param profileName - Profile name (default: 'default')
 * @returns Absolute path to the chromium profile directory
 */
export function getLiveTestProfilePath(profileName: string = DEFAULT_PROFILE_NAME): string {
  return path.join(PROFILES_BASE, profileName, 'browsers', 'chromium');
}

/**
 * Check if live tests should run.
 * Tests should be skipped if:
 * - SKIP_LIVE_TESTS environment variable is set
 * - CI environment is detected (CI=true)
 * - Profile directory does not exist
 *
 * @param profileName - Profile name to check (default: 'default')
 * @returns true if live tests should run, false if they should be skipped
 */
export function shouldRunLiveTests(profileName: string = DEFAULT_PROFILE_NAME): boolean {
  // Opt-in first: without it, nothing here touches a real account.
  if (!liveTestsOptedIn()) {
    return false;
  }

  // Check environment variables
  if (process.env[SKIP_LIVE_TESTS_ENV] === 'true' || process.env[SKIP_LIVE_TESTS_ENV] === '1') {
    return false;
  }

  // Check for CI environment
  if (process.env.CI === 'true' || process.env.CI === '1') {
    return false;
  }

  // Check if profile exists
  const profilePath = getLiveTestProfilePath(profileName);
  return fs.existsSync(profilePath);
}

/**
 * Get the reason why live tests are being skipped.
 * Useful for providing informative skip messages in tests.
 *
 * @param profileName - Profile name to check (default: 'default')
 * @returns Reason string or null if tests should run
 */
export function getLiveTestSkipReason(profileName: string = DEFAULT_PROFILE_NAME): string | null {
  if (!liveTestsOptedIn()) {
    return `${RUN_LIVE_TESTS_ENV} is not set; these tests drive real, logged-in accounts and spend real quota`;
  }

  if (process.env[SKIP_LIVE_TESTS_ENV] === 'true' || process.env[SKIP_LIVE_TESTS_ENV] === '1') {
    return `${SKIP_LIVE_TESTS_ENV} environment variable is set`;
  }

  if (process.env.CI === 'true' || process.env.CI === '1') {
    return 'CI environment detected (CI=true)';
  }

  const profilePath = getLiveTestProfilePath(profileName);
  if (!fs.existsSync(profilePath)) {
    return `Profile directory not found: ${profilePath}`;
  }

  return null;
}

/**
 * Launch a browser with an authenticated profile and anti-detection flags.
 * Creates a persistent browser context that uses cookies and localStorage from the profile.
 *
 * @param options - Configuration options
 * @returns LiveTestContext with browser, page, and profile path
 * @throws Error if profile doesn't exist or browser fails to launch
 *
 * @example
 * ```typescript
 * const ctx = await createLiveTestContext({ headless: false });
 * await ctx.page.goto('https://chatgpt.com');
 * // ... run tests
 * await closeLiveTestContext(ctx);
 * ```
 */
export async function createLiveTestContext(
  options?: LiveTestContextOptions,
): Promise<LiveTestContext> {
  // Auto-detect and configure persistent compositor if running
  configurePersistentCompositor();

  const profileName = options?.profileName ?? DEFAULT_PROFILE_NAME;
  const sourceProfilePath = getLiveTestProfilePath(profileName);
  const isolateProfile = options?.isolateProfile ?? true;

  // Verify profile exists
  if (!fs.existsSync(sourceProfilePath)) {
    throw new Error(
      `Profile directory not found: ${sourceProfilePath}. Run the login setup first.`,
    );
  }

  // Determine headless mode based on LIVE_TESTS_MODE or options.
  // An explicit LIVE_TESTS_MODE=headless override must win even if individual
  // tests were written with headless: false for local debugging.
  const displayMode = getLiveTestDisplayMode();
  const headless = displayMode === 'headless' ? true : (options?.headless ?? false);

  // Get system chromium path
  const chromiumPath = getChromiumPath();
  const profilePath = isolateProfile
    ? createIsolatedProfileCopy(sourceProfilePath)
    : sourceProfilePath;

  // Launch persistent context with anti-detection flags
  const browser = await chromium.launchPersistentContext(profilePath, {
    headless,
    executablePath: chromiumPath,
    timeout: options?.timeout ?? 30000,
    // Anti-detection flags to bypass Cloudflare CAPTCHA
    args: ANTI_DETECTION_ARGS,
    ignoreDefaultArgs: IGNORED_DEFAULT_ARGS,
    // Additional options for stability
    viewport: { width: 1280, height: 720 },
    locale: 'en-US',
  });

  // Get the default page or create a new one
  const pages = browser.pages();
  const page = pages.length > 0 ? pages[0] : await browser.newPage();

  return {
    browser,
    page,
    profilePath: sourceProfilePath,
    tempProfilePath: isolateProfile ? profilePath : undefined,
  };
}

/**
 * Close a live test context and clean up resources.
 * Should be called in afterEach or test cleanup to ensure browser is properly closed.
 *
 * @param ctx - The live test context to close
 */
export async function closeLiveTestContext(ctx: LiveTestContext): Promise<void> {
  try {
    await Promise.race([
      ctx.browser.close(),
      new Promise((_, reject) =>
        setTimeout(() => reject(new Error('Timed out closing live test browser context')), 5000),
      ),
    ]);
  } catch (error) {
    // Log but don't throw - cleanup should be best-effort
    console.warn('Warning: Failed to close browser context:', error);
  }

  if (ctx.tempProfilePath) {
    try {
      fs.rmSync(ctx.tempProfilePath, { recursive: true, force: true });
    } catch (error) {
      console.warn('Warning: Failed to remove temporary live test profile:', error);
    }
  }
}

/**
 * Wait for the page to be fully loaded and hydrated.
 * Waits for DOMContentLoaded, then additional time for JavaScript frameworks to hydrate.
 *
 * @param page - Playwright page to wait on
 * @param hydrationMs - Additional time to wait for JS hydration (default: 5000ms)
 */
export async function waitForPageReady(page: Page, hydrationMs: number = 5000): Promise<void> {
  // Wait for initial load
  await page.waitForLoadState('domcontentloaded');

  // Wait for JavaScript to hydrate (SPA frameworks need time)
  await page.waitForTimeout(hydrationMs);
}

/**
 * Check if a profile has valid cookies for a given origin.
 * This is a lightweight check that doesn't require launching the browser.
 *
 * @param profileName - Profile name to check
 * @param origin - Origin to check cookies for (e.g., 'https://chatgpt.com')
 * @returns true if cookies exist for the origin
 */
export function profileHasCookiesForOrigin(profileName: string, _origin: string): boolean {
  const profilePath = getLiveTestProfilePath(profileName);
  const cookiesPath = path.join(profilePath, 'Default', 'Cookies');

  // Check if cookies file exists and has non-zero size
  if (!fs.existsSync(cookiesPath)) {
    return false;
  }

  const stats = fs.statSync(cookiesPath);
  // A fresh profile has a ~4KB cookies file, authenticated profiles are larger
  // This is a heuristic - actual cookie inspection would require SQLite parsing
  return stats.size > 10 * 1024; // > 10KB suggests authenticated cookies
}

/**
 * Get metadata about a profile.
 * Reads the metadata.json file if it exists.
 *
 * @param profileName - Profile name to get metadata for
 * @returns Parsed metadata object or null if not found
 */
export function getProfileMetadata(profileName: string): Record<string, unknown> | null {
  const metadataPath = path.join(PROFILES_BASE, profileName, 'metadata.json');

  if (!fs.existsSync(metadataPath)) {
    return null;
  }

  try {
    const content = fs.readFileSync(metadataPath, 'utf-8');
    return JSON.parse(content) as Record<string, unknown>;
  } catch {
    return null;
  }
}

/**
 * Type guard to check if running in a test environment.
 * Useful for conditional logging in utilities.
 */
export function isTestEnvironment(): boolean {
  return process.env.NODE_ENV === 'test' || process.env.PLAYWRIGHT_TEST === '1';
}

/**
 * Check if write/mutating tests should run.
 * Write tests (prompt submission, creating chats, etc.) are skipped when:
 * - LIVE_TESTS_READONLY environment variable is set to 'true' or '1'
 *
 * Use this in tests that modify service state to allow read-only validation runs.
 *
 * @returns true if write tests should run, false if they should be skipped
 *
 * @example
 * ```typescript
 * test('submitting prompt triggers response', async () => {
 *   if (!shouldRunWriteTests()) {
 *     test.skip();
 *     return;
 *   }
 *   // ... test that submits a prompt
 * });
 * ```
 */
export function shouldRunWriteTests(): boolean {
  return !(process.env[READONLY_ENV] === 'true' || process.env[READONLY_ENV] === '1');
}

/**
 * Get the reason why write tests are being skipped.
 *
 * @returns Reason string or null if write tests should run
 */
export function getWriteTestSkipReason(): string | null {
  if (process.env[READONLY_ENV] === 'true' || process.env[READONLY_ENV] === '1') {
    return `${READONLY_ENV} environment variable is set (read-only mode)`;
  }
  return null;
}

/**
 * Get the current display mode for live tests.
 * Determines whether tests run headless or visible based on environment variables.
 *
 * Priority:
 * 1. LIVE_TESTS_MODE if set ('headless', 'visible', 'nested')
 * 2. LIVE_TESTS_HEADLESS for backwards compatibility
 * 3. Default to 'visible' for local development
 *
 * @returns 'headless' | 'visible' | 'nested'
 */
export function getLiveTestDisplayMode(): 'headless' | 'visible' | 'nested' {
  const mode = process.env[MODE_ENV]?.toLowerCase();

  if (mode === 'headless') {
    return 'headless';
  }
  if (mode === 'nested') {
    return 'nested';
  }
  if (mode === 'visible') {
    return 'visible';
  }

  // Backwards compatibility: check LIVE_TESTS_HEADLESS
  if (process.env[HEADLESS_ENV] === 'true' || process.env[HEADLESS_ENV] === '1') {
    return 'headless';
  }

  // Default to visible for development
  return 'visible';
}

/**
 * Helper to skip write tests with a descriptive message.
 * Call this at the start of tests that modify service state.
 *
 * @param testFn - The Jest test object (for calling test.skip)
 * @returns true if the test should continue, false if it was skipped
 *
 * @example
 * ```typescript
 * test('submitting prompt triggers response', async () => {
 *   if (skipIfReadOnly(test)) return;
 *   // ... test that submits a prompt
 * });
 * ```
 */
export function skipIfReadOnly(testFn: { skip: (reason?: string) => void }): boolean {
  const reason = getWriteTestSkipReason();
  if (reason) {
    testFn.skip(reason);
    return true;
  }
  return false;
}
