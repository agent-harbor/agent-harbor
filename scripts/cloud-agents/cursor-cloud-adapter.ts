/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Cursor Cloud Adapter
 *
 * Implements cloud-based asynchronous task execution for Cursor's cloud coding agent
 * using browser automation via Playwright. Unlike Jules which has a CLI, Cursor cloud
 * tasks are managed through the web interface at cursor.com/agents, requiring browser
 * automation for programmatic access.
 *
 * Browser Automation Strategy:
 * - Uses Playwright for web UI interaction
 * - Persistent browser context preserves authentication
 * - Flexible selectors with multiple fallback strategies
 * - Clear error messages for selector failures
 *
 * References:
 * - Spec: specs/Public/3rd-Party-Agents/Cursor-Cloud.md
 * - Web UI: https://cursor.com/agents
 * - CLI handoff: cursor-agent "& <prompt>"
 */

import type { Browser, BrowserContext, Page } from 'playwright';
import { chromium } from 'playwright';
import { homedir } from 'os';
import { join } from 'path';
import type {
  ICloudCodingAgent,
  TaskSubmitOptions,
  TaskSubmitResult,
  TaskStatusInfo,
  TaskListEntry,
  TaskResults,
  ServiceConfig,
} from '../cloud-coding-interfaces.js';
import { CloudCodingAgentError, ErrorCode, TaskStatus } from '../cloud-coding-interfaces.js';
import { launchPersistentBrowser, getHydrationWaitTime } from './anti-detection.js';
import { humanTypeText, humanClick, waitRandom } from './human-timing.js';
import { globalPerformanceMonitor, MetricType } from './performance-monitor.js';
import { retryWithBackoff, RETRY_PRESETS } from './retry-utils.js';

/**
 * Cursor Cloud configuration
 */
export interface CursorCloudConfig extends Partial<ServiceConfig> {
  /** Path to browser profile directory (default: ~/.local/share/agent-browser-profiles/cursor/) */
  browserProfile?: string;

  /** Run browser in headless mode (default: true) */
  headless?: boolean;

  /** Browser navigation timeout in milliseconds (default: 30000) */
  navigationTimeout?: number;

  /** Base URL for Cursor agents (default: https://cursor.com/agents) */
  baseUrl?: string;

  /** Whether to reuse existing browser context (default: true for performance) */
  reuseBrowserContext?: boolean;
}

/**
 * Cursor Cloud Adapter
 *
 * Provides cloud-based asynchronous coding agent functionality for Cursor using
 * browser automation. Since Cursor doesn't expose a programmatic API for cloud
 * task management, this adapter uses Playwright to interact with the web UI.
 *
 * Authentication:
 * - Requires manual login to cursor.com/agents first
 * - Browser profile preserves authentication state
 * - Adapter detects if not logged in and provides clear error
 *
 * Selector Strategy:
 * - Multiple selector approaches (data-testid, aria-label, text content)
 * - Fallback strategies when primary selectors fail
 * - Clear error messages with guidance for manual exploration
 * - Selectors documented with update instructions
 */
export class CursorCloudAdapter implements ICloudCodingAgent {
  readonly name = 'Cursor Cloud';

  private config: {
    cliCommand: string;
    defaultTimeout: number;
    browserProfile: string;
    headless: boolean;
    navigationTimeout: number;
    baseUrl: string;
    reuseBrowserContext: boolean;
    defaultRepo?: string;
  };
  private browser: Browser | null = null;
  private context: BrowserContext | null = null;
  private page: Page | null = null;
  private lastAuthCheck: Date | null = null;
  private authCheckIntervalMs = 300000; // Check auth every 5 minutes

  constructor(config?: CursorCloudConfig) {
    // Default configuration
    const defaultBrowserProfile = join(homedir(), '.local/share/agent-browser-profiles/cursor');

    this.config = {
      cliCommand: 'cursor-agent', // For reference only, not used for cloud operations
      defaultTimeout: 60000,
      browserProfile: defaultBrowserProfile,
      headless: true,
      navigationTimeout: 30000,
      baseUrl: 'https://cursor.com/agents',
      reuseBrowserContext: true,
      ...config,
    };
  }

  /**
   * Initialize browser and navigate to Cursor agents page
   *
   * This method:
   * 1. Launches Chromium browser (or reuses existing) with anti-detection measures
   * 2. Creates/reuses persistent context with authentication
   * 3. Navigates to cursor.com/agents with retry logic
   * 4. Waits for JavaScript hydration
   * 5. Checks if user is authenticated
   *
   * @throws CloudCodingAgentError if browser initialization fails
   */
  private async initBrowser(): Promise<Page> {
    const endTiming = globalPerformanceMonitor.startTiming(
      MetricType.NAVIGATION,
      'Cursor browser init',
      { service: 'Cursor' },
    );

    try {
      // Reuse existing page if available
      if (this.page && this.config.reuseBrowserContext) {
        try {
          // Verify page is still valid
          await this.page.title();
          endTiming({ success: true });
          return this.page;
        } catch {
          // Page is closed or invalid, recreate
          this.page = null;
          this.context = null;
          this.browser = null;
        }
      }

      // Launch browser with anti-detection measures and retry logic
      const result = await retryWithBackoff(
        async () => {
          // Launch browser if needed (using anti-detection config)
          if (!this.browser) {
            const launchResult = await launchPersistentBrowser(chromium, {
              profilePath: this.config.browserProfile,
              headless: this.config.headless,
              timeout: this.config.navigationTimeout,
            });
            this.context = launchResult.context;
          }

          // Create page if needed
          if (!this.page && this.context) {
            this.page = await this.context.newPage();
            this.page.setDefaultNavigationTimeout(this.config.navigationTimeout);
          }

          if (!this.page) {
            throw new Error('Failed to create page');
          }

          // Navigate to Cursor agents page
          await this.page.goto(this.config.baseUrl, { waitUntil: 'networkidle' });

          // Wait for JavaScript hydration (Cursor uses SPA framework)
          const hydrationWait = getHydrationWaitTime('Cursor');
          await this.page.waitForTimeout(hydrationWait);

          return this.page;
        },
        {
          ...RETRY_PRESETS.STANDARD,
          onRetry: (attempt, error, delay) => {
            console.warn(
              `Retrying Cursor browser init (attempt ${attempt}) after ${delay}ms: ${error.message}`,
            );
          },
        },
      );

      endTiming({ success: true });
      return result;
    } catch (error) {
      endTiming({ success: false, error: error instanceof Error ? error.message : String(error) });
      throw new CloudCodingAgentError(
        `Failed to initialize browser: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.NETWORK_ERROR,
        error,
      );
    }
  }

  /**
   * Close browser and cleanup resources
   */
  private async closeBrowser(): Promise<void> {
    try {
      if (this.page) {
        await this.page.close();
        this.page = null;
      }
      if (this.context) {
        await this.context.close();
        this.context = null;
      }
      if (this.browser) {
        await this.browser.close();
        this.browser = null;
      }
    } catch (error) {
      // Ignore cleanup errors
      console.warn('Error during browser cleanup:', error);
    }
  }

  /**
   * Check if user is authenticated with Cursor
   *
   * Authentication detection strategy:
   * 1. Check for user menu/avatar (indicates logged in)
   * 2. Check for login/sign-in button (indicates not logged in)
   * 3. Check URL for auth-related redirects
   *
   * TODO: Update selectors after manual UI exploration
   * Common patterns to look for:
   * - User menu: [data-testid="user-menu"], [aria-label="User menu"], button[class*="user"]
   * - Login button: button:has-text("Log in"), a:has-text("Sign in"), [data-testid="login"]
   * - Avatar: img[alt*="avatar"], [data-testid="user-avatar"]
   *
   * @param page - Playwright page instance
   * @returns true if authenticated, false otherwise
   */
  private async checkAuthentication(page: Page): Promise<boolean> {
    try {
      // Strategy 1: Look for user menu or avatar (indicates logged in)
      const userMenuSelectors = [
        '[data-testid="user-menu"]',
        '[aria-label="User menu"]',
        '[aria-label*="account"]',
        'button[class*="user"]',
        'img[alt*="avatar"]',
        '[data-testid="user-avatar"]',
      ];

      for (const selector of userMenuSelectors) {
        const element = await page.locator(selector).first();
        if (await element.isVisible({ timeout: 2000 }).catch(() => false)) {
          return true;
        }
      }

      // Strategy 2: Look for login/sign-in button (indicates not logged in)
      const loginSelectors = [
        'button:has-text("Log in")',
        'a:has-text("Sign in")',
        'button:has-text("Sign in")',
        '[data-testid="login"]',
        '[data-testid="sign-in"]',
      ];

      for (const selector of loginSelectors) {
        const element = await page.locator(selector).first();
        if (await element.isVisible({ timeout: 2000 }).catch(() => false)) {
          return false;
        }
      }

      // Strategy 3: Check URL for auth redirects
      const url = page.url();
      if (url.includes('/login') || url.includes('/signin') || url.includes('/auth')) {
        return false;
      }

      // Strategy 4: Look for page content that indicates logged in state
      // Check for repository list, session list, or other logged-in content
      const contentSelectors = [
        '[data-testid="repo-list"]',
        '[data-testid="session-list"]',
        'h1:has-text("Agents")',
        'h2:has-text("Cloud Agents")',
      ];

      for (const selector of contentSelectors) {
        const element = await page.locator(selector).first();
        if (await element.isVisible({ timeout: 2000 }).catch(() => false)) {
          return true;
        }
      }

      // If we can't determine auth state, assume not authenticated
      // Better to fail with helpful error than proceed with false assumption
      return false;
    } catch (error) {
      console.warn('Error checking authentication:', error);
      return false;
    }
  }

  /**
   * Check if Cursor CLI is installed
   *
   * Note: This checks for the cursor-agent CLI, but cloud operations
   * use browser automation, not CLI commands.
   *
   * @returns true if CLI is available
   */
  async isInstalled(): Promise<boolean> {
    // Cursor cloud adapter uses browser automation, not CLI
    // We check if Playwright/browser is available instead
    try {
      const browser = await chromium.launch({ headless: true });
      await browser.close();
      return true;
    } catch {
      return false;
    }
  }

  /**
   * Check if user is authenticated with Cursor cloud
   *
   * Opens browser and checks if user is logged in to cursor.com/agents.
   * Caches result for authCheckIntervalMs to avoid excessive checks.
   *
   * @param forceCheck - Force authentication check even if recently checked
   * @returns true if authenticated
   */
  async isAuthenticated(forceCheck: boolean = false): Promise<boolean> {
    const endTiming = globalPerformanceMonitor.startTiming(
      MetricType.AUTH_CHECK,
      'Cursor auth check',
      { service: 'Cursor' },
    );

    try {
      // Use cached result if available and not forcing check
      if (!forceCheck && this.lastAuthCheck) {
        const timeSinceCheck = Date.now() - this.lastAuthCheck.getTime();
        if (timeSinceCheck < this.authCheckIntervalMs) {
          endTiming({ success: true });
          return true; // Assume still authenticated
        }
      }

      const page = await this.initBrowser();
      const isAuth = await this.checkAuthentication(page);

      // Update last check time if authenticated
      if (isAuth) {
        this.lastAuthCheck = new Date();
      }

      // Don't close browser if reusing context
      if (!this.config.reuseBrowserContext) {
        await this.closeBrowser();
      }

      endTiming({ success: isAuth });
      return isAuth;
    } catch (error) {
      endTiming({ success: false, error: error instanceof Error ? error.message : String(error) });
      return false;
    }
  }

  /**
   * Submit a new task to Cursor cloud
   *
   * Browser automation flow:
   * 1. Navigate to cursor.com/agents
   * 2. Check authentication
   * 3. Select repository from dropdown/UI
   * 4. Enter task description in input field
   * 5. Click submit button
   * 6. Extract session ID from URL or response
   * 7. Return session info
   *
   * TODO: Update selectors after manual UI exploration
   *
   * Repository selector patterns to look for:
   * - [data-testid="repo-selector"]
   * - select[name="repository"]
   * - button:has-text("Select Repository")
   * - [aria-label="Repository"]
   *
   * Task input patterns to look for:
   * - [data-testid="task-input"]
   * - textarea[placeholder*="task"]
   * - textarea[placeholder*="describe"]
   * - [aria-label="Task description"]
   *
   * Submit button patterns to look for:
   * - button:has-text("Submit")
   * - button:has-text("Start Agent")
   * - button:has-text("Create Task")
   * - [data-testid="submit-task"]
   *
   * @param options - Task submission options
   * @returns Task submission result with session ID
   * @throws CloudCodingAgentError if submission fails
   */
  async submitTask(options: TaskSubmitOptions): Promise<TaskSubmitResult> {
    const endTiming = globalPerformanceMonitor.startTiming(
      MetricType.TASK_SUBMIT,
      'Cursor task submit',
      { service: 'Cursor' },
    );

    // Validate inputs
    if (!options.repo) {
      endTiming({ success: false, error: 'Repository name is required' });
      throw new CloudCodingAgentError('Repository name is required', ErrorCode.SUBMIT_FAILED);
    }
    if (!options.prompt) {
      endTiming({ success: false, error: 'Task prompt is required' });
      throw new CloudCodingAgentError('Task prompt is required', ErrorCode.SUBMIT_FAILED);
    }

    let page: Page;
    try {
      page = await this.initBrowser();
    } catch (error) {
      endTiming({ success: false, error: error instanceof Error ? error.message : String(error) });
      throw new CloudCodingAgentError(
        `Failed to initialize browser: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.NETWORK_ERROR,
        error,
      );
    }

    try {
      // Check authentication
      const isAuth = await this.checkAuthentication(page);
      if (!isAuth) {
        throw new CloudCodingAgentError(
          'Not authenticated with Cursor. Please log in to cursor.com/agents first.\n\n' +
            'To authenticate:\n' +
            '1. Run with headless=false to see browser window\n' +
            '2. Manually log in to cursor.com/agents\n' +
            '3. Browser profile will save authentication for future use',
          ErrorCode.NOT_AUTHENTICATED,
        );
      }

      // Strategy 1: Try to find and click repository selector
      const repoSelectors = [
        '[data-testid="repo-selector"]',
        '[data-testid="repository-select"]',
        'select[name="repository"]',
        'button:has-text("Select Repository")',
        '[aria-label="Repository"]',
        '[aria-label="Select repository"]',
      ];

      let repoSelected = false;
      for (const selector of repoSelectors) {
        try {
          const element = page.locator(selector).first();
          if (await element.isVisible({ timeout: 2000 })) {
            // Click to open dropdown with human-like timing
            await humanClick(element);

            // Try to select the repository
            // Look for list item or option matching repo name
            const repoOption = page.locator(`text="${options.repo}"`).first();
            if (await repoOption.isVisible({ timeout: 2000 })) {
              await humanClick(repoOption);
              repoSelected = true;
              break;
            }

            // Alternative: try option element
            const optionElement = page.locator(`option:has-text("${options.repo}")`).first();
            if (await optionElement.isVisible({ timeout: 2000 })) {
              await element.selectOption({ label: options.repo });
              // Add small delay after selection
              await waitRandom(page, 100, 300);
              repoSelected = true;
              break;
            }
          }
        } catch {
          // Try next selector
          continue;
        }
      }

      if (!repoSelected) {
        throw new CloudCodingAgentError(
          `Failed to select repository "${options.repo}". UI selectors may need updating.\n\n` +
            'To fix:\n' +
            '1. Open cursor.com/agents in browser\n' +
            '2. Inspect repository selector element\n' +
            '3. Update repoSelectors array in submitTask() method\n' +
            '4. Look for data-testid, aria-label, or unique class names',
          ErrorCode.SUBMIT_FAILED,
        );
      }

      // Strategy 2: Find and fill task input field
      const inputSelectors = [
        '[data-testid="task-input"]',
        '[data-testid="prompt-input"]',
        'textarea[placeholder*="task"]',
        'textarea[placeholder*="describe"]',
        'textarea[placeholder*="what"]',
        '[aria-label="Task description"]',
        '[aria-label="Prompt"]',
        'textarea[name="prompt"]',
      ];

      let inputFilled = false;
      for (const selector of inputSelectors) {
        try {
          const element = page.locator(selector).first();
          if (await element.isVisible({ timeout: 2000 })) {
            // Use human-like typing with proper event triggering
            await humanTypeText(element, options.prompt);
            inputFilled = true;
            break;
          }
        } catch {
          continue;
        }
      }

      if (!inputFilled) {
        throw new CloudCodingAgentError(
          'Failed to find task input field. UI selectors may need updating.\n\n' +
            'To fix:\n' +
            '1. Open cursor.com/agents in browser\n' +
            '2. Inspect task input textarea element\n' +
            '3. Update inputSelectors array in submitTask() method',
          ErrorCode.SUBMIT_FAILED,
        );
      }

      // Strategy 3: Find and click submit button
      const submitSelectors = [
        'button:has-text("Submit")',
        'button:has-text("Start Agent")',
        'button:has-text("Create Task")',
        'button:has-text("Run")',
        '[data-testid="submit-task"]',
        '[data-testid="start-agent"]',
        '[aria-label="Submit task"]',
        'button[type="submit"]',
      ];

      let submitClicked = false;
      for (const selector of submitSelectors) {
        try {
          const element = page.locator(selector).first();
          if (await element.isVisible({ timeout: 2000 })) {
            // Use human-like click with timing
            await humanClick(element);
            submitClicked = true;
            break;
          }
        } catch {
          continue;
        }
      }

      if (!submitClicked) {
        throw new CloudCodingAgentError(
          'Failed to find submit button. UI selectors may need updating.\n\n' +
            'To fix:\n' +
            '1. Open cursor.com/agents in browser\n' +
            '2. Inspect submit button element\n' +
            '3. Update submitSelectors array in submitTask() method',
          ErrorCode.SUBMIT_FAILED,
        );
      }

      // Wait for navigation to session page or success indicator
      await page.waitForTimeout(2000); // Give UI time to respond

      // Strategy 4: Extract session ID from URL or page content
      const url = page.url();
      let sessionId: string | null = null;

      // Try to extract from URL (e.g., cursor.com/agents/session/abc123)
      const urlMatch = url.match(/\/(?:session|agent|task)\/([a-zA-Z0-9_-]+)/);
      if (urlMatch && urlMatch[1]) {
        sessionId = urlMatch[1];
      }

      // If not in URL, try to find in page content
      if (!sessionId) {
        const sessionPatterns = [
          /Session ID:\s*([a-zA-Z0-9_-]+)/,
          /Session:\s*([a-zA-Z0-9_-]+)/,
          /Task ID:\s*([a-zA-Z0-9_-]+)/,
        ];

        const pageContent = await page.content();
        for (const pattern of sessionPatterns) {
          const match = pageContent.match(pattern);
          if (match && match[1]) {
            sessionId = match[1];
            break;
          }
        }
      }

      // If still no session ID, use URL path as fallback
      if (!sessionId) {
        sessionId = url.split('/').pop() || `cursor_${Date.now()}`;
      }

      const result = {
        sessionId,
        status: TaskStatus.QUEUED,
        repo: options.repo,
        branch: options.branch,
        message: 'Task submitted successfully to Cursor cloud',
        submittedAt: new Date().toISOString(),
      };

      endTiming({ success: true });
      return result;
    } catch (error) {
      endTiming({ success: false, error: error instanceof Error ? error.message : String(error) });
      if (error instanceof CloudCodingAgentError) {
        throw error;
      }
      throw new CloudCodingAgentError(
        `Failed to submit task: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.SUBMIT_FAILED,
        error,
      );
    } finally {
      // Cleanup if not reusing context
      if (!this.config.reuseBrowserContext) {
        await this.closeBrowser();
      }
    }
  }

  /**
   * Get task status
   *
   * Browser automation flow:
   * 1. Navigate to session URL or agents page
   * 2. Find session by ID
   * 3. Extract status (queued/running/completed/failed)
   * 4. Extract progress information
   * 5. Extract PR URL if completed
   *
   * TODO: Update selectors after manual UI exploration
   *
   * @param sessionId - Unique task/session ID
   * @returns Task status information
   * @throws CloudCodingAgentError if status query fails
   */
  async getTaskStatus(sessionId: string): Promise<TaskStatusInfo> {
    if (!sessionId) {
      throw new CloudCodingAgentError('Session ID is required', ErrorCode.INVALID_SESSION);
    }

    let page: Page;
    try {
      page = await this.initBrowser();
    } catch (error) {
      throw new CloudCodingAgentError(
        `Failed to initialize browser: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.NETWORK_ERROR,
        error,
      );
    }

    try {
      // Try to navigate directly to session URL
      const sessionUrl = `${this.config.baseUrl}/session/${sessionId}`;
      try {
        await page.goto(sessionUrl, { waitUntil: 'networkidle', timeout: 10000 });
      } catch {
        // If direct navigation fails, go to main agents page and search
        await page.goto(this.config.baseUrl, { waitUntil: 'networkidle' });
      }

      // Check authentication
      const isAuth = await this.checkAuthentication(page);
      if (!isAuth) {
        throw new CloudCodingAgentError(
          'Not authenticated with Cursor. Please log in to cursor.com/agents first.',
          ErrorCode.NOT_AUTHENTICATED,
        );
      }

      // Extract status information from page
      const status = await this.extractTaskStatusFromPage(page, sessionId);

      return status;
    } catch (error) {
      if (error instanceof CloudCodingAgentError) {
        throw error;
      }
      throw new CloudCodingAgentError(
        `Failed to get task status: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.STATUS_FAILED,
        error,
      );
    } finally {
      if (!this.config.reuseBrowserContext) {
        await this.closeBrowser();
      }
    }
  }

  /**
   * Extract task status information from current page
   *
   * This method looks for status indicators in the page content using
   * multiple selector strategies.
   *
   * @param page - Playwright page instance
   * @param sessionId - Session ID to look for
   * @returns Task status information
   */
  private async extractTaskStatusFromPage(page: Page, sessionId: string): Promise<TaskStatusInfo> {
    // Extract status
    let status: TaskStatus = TaskStatus.QUEUED;
    const pageContent = await page.content();
    const pageText = await page.textContent('body').catch(() => '');

    // Look for status keywords
    const lowerText = (pageContent + pageText).toLowerCase();
    if (
      lowerText.includes('completed') ||
      lowerText.includes('done') ||
      lowerText.includes('finished')
    ) {
      status = TaskStatus.COMPLETED;
    } else if (
      lowerText.includes('running') ||
      lowerText.includes('in progress') ||
      lowerText.includes('active')
    ) {
      status = TaskStatus.RUNNING;
    } else if (lowerText.includes('failed') || lowerText.includes('error')) {
      status = TaskStatus.FAILED;
    } else if (lowerText.includes('cancelled') || lowerText.includes('canceled')) {
      status = TaskStatus.CANCELLED;
    }

    // Extract repo (look for repo name pattern)
    let repo = '';
    const repoMatch = pageText?.match(/\b([a-zA-Z0-9_-]+\/[a-zA-Z0-9_.-]+)\b/);
    if (repoMatch) {
      repo = repoMatch[1];
    }

    // Extract branch
    let branch: string | undefined;
    const branchMatch = pageText?.match(/Branch:\s*([a-zA-Z0-9_./-]+)/i);
    if (branchMatch) {
      branch = branchMatch[1];
    }

    // Extract PR URL
    let prUrl: string | undefined;
    const prUrlMatch = pageContent.match(/(https?:\/\/github\.com\/[^/]+\/[^/]+\/pull\/\d+)/);
    if (prUrlMatch) {
      prUrl = prUrlMatch[1];
    }

    // Extract progress message
    let progress: string | undefined;
    const progressSelectors = [
      '[data-testid="progress-message"]',
      '[class*="progress"]',
      '[class*="status-message"]',
    ];

    for (const selector of progressSelectors) {
      const text = await page
        .locator(selector)
        .first()
        .textContent()
        .catch(() => null);
      if (text && text.trim()) {
        progress = text.trim();
        break;
      }
    }

    // Extract error message if failed
    let error: string | undefined;
    if (status === 'failed') {
      const errorSelectors = [
        '[data-testid="error-message"]',
        '[class*="error"]',
        '[role="alert"]',
      ];

      for (const selector of errorSelectors) {
        const text = await page
          .locator(selector)
          .first()
          .textContent()
          .catch(() => null);
        if (text && text.trim()) {
          error = text.trim();
          break;
        }
      }
    }

    return {
      sessionId,
      status,
      repo,
      branch,
      prUrl,
      progress,
      error,
      updatedAt: new Date().toISOString(),
    };
  }

  /**
   * List all tasks
   *
   * Browser automation flow:
   * 1. Navigate to cursor.com/agents
   * 2. Extract list of all visible tasks/sessions
   * 3. Parse session IDs, repos, statuses
   *
   * TODO: Update selectors after manual UI exploration
   *
   * @returns Array of task list entries
   * @throws CloudCodingAgentError if listing fails
   */
  async listTasks(): Promise<TaskListEntry[]> {
    let page: Page;
    try {
      page = await this.initBrowser();
    } catch (error) {
      throw new CloudCodingAgentError(
        `Failed to initialize browser: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.NETWORK_ERROR,
        error,
      );
    }

    try {
      // Navigate to agents page
      await page.goto(this.config.baseUrl, { waitUntil: 'networkidle' });

      // Check authentication
      const isAuth = await this.checkAuthentication(page);
      if (!isAuth) {
        throw new CloudCodingAgentError(
          'Not authenticated with Cursor. Please log in to cursor.com/agents first.',
          ErrorCode.NOT_AUTHENTICATED,
        );
      }

      // Look for task/session list container
      // Note: Reserved for future use when we need to locate the list container
      const _listSelectors = [
        '[data-testid="session-list"]',
        '[data-testid="task-list"]',
        '[class*="session-list"]',
        '[class*="task-list"]',
      ];

      const tasks: TaskListEntry[] = [];

      // Try to find task list items
      const itemSelectors = [
        '[data-testid="session-item"]',
        '[data-testid="task-item"]',
        '[class*="session-item"]',
        '[class*="task-item"]',
      ];

      for (const itemSelector of itemSelectors) {
        const items = page.locator(itemSelector);
        const count = await items.count();

        if (count > 0) {
          // Found task items, extract info from each
          for (let i = 0; i < count; i++) {
            const item = items.nth(i);
            const text = await item.textContent();
            const html = await item.innerHTML();

            if (!text) continue;

            // Extract session ID
            const sessionMatch = text.match(/\b([a-zA-Z0-9_-]{8,})\b/);
            const sessionId = sessionMatch ? sessionMatch[1] : `session_${i}`;

            // Extract repo
            const repoMatch = text.match(/\b([a-zA-Z0-9_-]+\/[a-zA-Z0-9_.-]+)\b/);
            const repo = repoMatch ? repoMatch[1] : '';

            // Extract status
            const lowerText = text.toLowerCase();
            let status: TaskStatus = TaskStatus.QUEUED;
            if (lowerText.includes('completed')) status = TaskStatus.COMPLETED;
            else if (lowerText.includes('running')) status = TaskStatus.RUNNING;
            else if (lowerText.includes('failed')) status = TaskStatus.FAILED;
            else if (lowerText.includes('cancelled')) status = TaskStatus.CANCELLED;

            // Extract PR URL
            const prUrlMatch = html.match(/(https?:\/\/github\.com\/[^"']+\/pull\/\d+)/);
            const prUrl = prUrlMatch ? prUrlMatch[1] : undefined;

            if (repo) {
              tasks.push({
                sessionId,
                repo,
                status,
                prUrl,
              });
            }
          }
          break;
        }
      }

      return tasks;
    } catch (error) {
      if (error instanceof CloudCodingAgentError) {
        throw error;
      }
      throw new CloudCodingAgentError(
        `Failed to list tasks: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.LIST_FAILED,
        error,
      );
    } finally {
      if (!this.config.reuseBrowserContext) {
        await this.closeBrowser();
      }
    }
  }

  /**
   * Pull results from completed task
   *
   * Browser automation flow:
   * 1. Navigate to session page
   * 2. Extract PR URL
   * 3. Extract branch name
   * 4. Extract changes summary
   *
   * TODO: Update selectors after manual UI exploration
   *
   * @param sessionId - Unique task/session ID
   * @returns Task results
   * @throws CloudCodingAgentError if pull fails
   */
  async pullResults(sessionId: string): Promise<TaskResults> {
    if (!sessionId) {
      throw new CloudCodingAgentError('Session ID is required', ErrorCode.INVALID_SESSION);
    }

    let page: Page;
    try {
      page = await this.initBrowser();
    } catch (error) {
      throw new CloudCodingAgentError(
        `Failed to initialize browser: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.NETWORK_ERROR,
        error,
      );
    }

    try {
      // Navigate to session URL
      const sessionUrl = `${this.config.baseUrl}/session/${sessionId}`;
      await page.goto(sessionUrl, { waitUntil: 'networkidle' });

      // Check authentication
      const isAuth = await this.checkAuthentication(page);
      if (!isAuth) {
        throw new CloudCodingAgentError(
          'Not authenticated with Cursor. Please log in to cursor.com/agents first.',
          ErrorCode.NOT_AUTHENTICATED,
        );
      }

      // Extract results
      const pageContent = await page.content();
      const pageText = await page.textContent('body').catch(() => '');

      // Extract repo
      let repo = '';
      const repoMatch = pageText?.match(/\b([a-zA-Z0-9_-]+\/[a-zA-Z0-9_.-]+)\b/);
      if (repoMatch) {
        repo = repoMatch[1];
      }

      // Extract branch
      let branch: string | undefined;
      const branchMatch = pageText?.match(/Branch:\s*([a-zA-Z0-9_./-]+)/i);
      if (branchMatch) {
        branch = branchMatch[1];
      }

      // Extract PR URL
      let prUrl: string | undefined;
      const prUrlMatch = pageContent.match(/(https?:\/\/github\.com\/[^"']+\/pull\/\d+)/);
      if (prUrlMatch) {
        prUrl = prUrlMatch[1];
      }

      // Extract changes summary
      let changes: string | undefined;
      const changesSelectors = [
        '[data-testid="changes-summary"]',
        '[class*="changes"]',
        '[class*="summary"]',
      ];

      for (const selector of changesSelectors) {
        const text = await page
          .locator(selector)
          .first()
          .textContent()
          .catch(() => null);
        if (text && text.trim()) {
          changes = text.trim();
          break;
        }
      }

      // Extract files modified (look for file list)
      const filesModified: string[] = [];
      const fileSelectors = [
        '[data-testid="file-list"] li',
        '[class*="file-list"] li',
        '[class*="files"] li',
      ];

      for (const selector of fileSelectors) {
        const items = page.locator(selector);
        const count = await items.count();
        if (count > 0) {
          for (let i = 0; i < count; i++) {
            const text = await items.nth(i).textContent();
            if (text && text.trim()) {
              filesModified.push(text.trim());
            }
          }
          break;
        }
      }

      return {
        sessionId,
        repo,
        branch,
        prUrl,
        changes,
        filesModified: filesModified.length > 0 ? filesModified : undefined,
        completedAt: new Date().toISOString(),
      };
    } catch (error) {
      if (error instanceof CloudCodingAgentError) {
        throw error;
      }
      throw new CloudCodingAgentError(
        `Failed to pull results: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.PULL_FAILED,
        error,
      );
    } finally {
      if (!this.config.reuseBrowserContext) {
        await this.closeBrowser();
      }
    }
  }

  /**
   * Cleanup method to close browser resources
   *
   * Call this when done using the adapter to free resources
   */
  async cleanup(): Promise<void> {
    await this.closeBrowser();
  }
}
