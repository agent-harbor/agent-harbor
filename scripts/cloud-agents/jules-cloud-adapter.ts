/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Jules Cloud Adapter
 *
 * Implements cloud-based asynchronous task execution for Google's Jules coding agent.
 * Jules runs tasks in Google's cloud VMs, creates branches, and submits pull requests.
 *
 * CLI Commands:
 * - jules remote new --repo <repo> --session "<prompt>" [--parallel N]
 * - jules remote list [--repo]
 * - jules remote status --session <id>
 * - jules remote pull --session <id>
 *
 * References:
 * - Documentation: https://jules.google/docs/cli/reference/
 * - Spec: specs/Public/3rd-Party-Agents/Jules-Cloud.md
 */

import { spawn } from 'child_process';
import type {
  ICloudCodingAgent,
  TaskSubmitOptions,
  TaskSubmitResult,
  TaskStatusInfo,
  TaskListEntry,
  TaskResults,
  TaskStatus,
  CliResult,
  ServiceConfig,
} from '../cloud-coding-interfaces.js';
import { CloudCodingAgentError, ErrorCode } from '../cloud-coding-interfaces.js';
import { globalPerformanceMonitor, MetricType } from './performance-monitor.js';
import { retryWithBackoff, RETRY_PRESETS } from './retry-utils.js';

/**
 * Jules Cloud Adapter
 *
 * Wraps the `jules` CLI to provide cloud-based asynchronous coding agent functionality.
 * Tasks are submitted to Google's cloud infrastructure and run in isolated VMs.
 */
export class JulesCloudAdapter implements ICloudCodingAgent {
  readonly name = 'Jules';

  private config: ServiceConfig;

  constructor(config?: Partial<ServiceConfig>) {
    // Default configuration
    this.config = {
      cliCommand: 'jules',
      defaultTimeout: 60000, // 60 seconds for CLI operations
      ...config,
    };
  }

  /**
   * Execute a CLI command and return the result with retry logic
   *
   * @param args - Command arguments
   * @param timeout - Optional timeout in milliseconds
   * @param metricName - Optional metric name for performance tracking
   * @returns CLI execution result
   */
  private async executeCli(
    args: string[],
    timeout?: number,
    metricName?: string,
  ): Promise<CliResult> {
    const endTiming = metricName
      ? globalPerformanceMonitor.startTiming(MetricType.CUSTOM, metricName, {
          service: 'Jules',
        })
      : null;

    try {
      const result = await retryWithBackoff(
        async () => {
          return new Promise<CliResult>((resolve, reject) => {
            const timeoutMs = timeout || this.config.defaultTimeout || 60000;
            let stdout = '';
            let stderr = '';
            let timedOut = false;

            // Spawn the jules process
            const proc = spawn(this.config.cliCommand, args, {
              stdio: ['ignore', 'pipe', 'pipe'],
            });

            // Set timeout
            const timer = setTimeout(() => {
              timedOut = true;
              proc.kill('SIGTERM');
              reject(
                new CloudCodingAgentError(
                  `Jules CLI command timed out after ${timeoutMs}ms`,
                  ErrorCode.NETWORK_ERROR,
                ),
              );
            }, timeoutMs);

            // Capture stdout
            proc.stdout?.on('data', data => {
              stdout += data.toString();
            });

            // Capture stderr
            proc.stderr?.on('data', data => {
              stderr += data.toString();
            });

            // Handle process exit
            proc.on('close', code => {
              clearTimeout(timer);
              if (!timedOut) {
                resolve({
                  exitCode: code || 0,
                  stdout,
                  stderr,
                  success: code === 0,
                });
              }
            });

            // Handle process error
            proc.on('error', err => {
              clearTimeout(timer);
              if (!timedOut) {
                reject(
                  new CloudCodingAgentError(
                    `Failed to execute Jules CLI: ${err.message}`,
                    ErrorCode.CLI_NOT_INSTALLED,
                    err,
                  ),
                );
              }
            });
          });
        },
        {
          ...RETRY_PRESETS.STANDARD,
          onRetry: (attempt, error, delay) => {
            console.warn(
              `Retrying Jules CLI command (attempt ${attempt}) after ${delay}ms: ${error.message}`,
            );
          },
        },
      );

      endTiming?.({ success: result.success });
      return result;
    } catch (error) {
      endTiming?.({
        success: false,
        error: error instanceof Error ? error.message : String(error),
      });
      throw error;
    }
  }

  /**
   * Check if the Jules CLI is installed
   *
   * Runs `jules --version` to verify installation.
   *
   * @returns true if CLI is available
   */
  async isInstalled(): Promise<boolean> {
    try {
      const result = await this.executeCli(['--version'], 5000);
      return result.success;
    } catch {
      return false;
    }
  }

  /**
   * Check if user is authenticated with Jules
   *
   * Runs `jules auth status` to check authentication.
   *
   * @returns true if authenticated
   */
  async isAuthenticated(): Promise<boolean> {
    try {
      const result = await this.executeCli(['auth', 'status'], 10000);
      // Jules returns 0 if authenticated, non-zero if not
      // Also check for keywords like "authenticated" or "logged in" in output
      if (!result.success) {
        return false;
      }
      const output = (result.stdout + result.stderr).toLowerCase();
      return (
        output.includes('authenticated') ||
        output.includes('logged in') ||
        output.includes('active')
      );
    } catch {
      return false;
    }
  }

  /**
   * Submit a new task to Jules cloud
   *
   * Executes: jules remote new --repo <repo> --session "<prompt>" [--parallel N]
   *
   * Output parsing strategy:
   * - Look for session ID (format: ses_XXXXX or similar alphanumeric ID)
   * - Extract status keywords: "Queued", "Running", "Starting"
   * - Extract branch name if mentioned
   *
   * Example output:
   * ```
   * Session created: ses_abc123
   * Repository: zah/dotfiles-vim
   * Status: Queued
   * Branch: jules-ses_abc123
   * ```
   *
   * @param options - Task submission options
   * @returns Task submission result with session ID
   * @throws CloudCodingAgentError if submission fails
   */
  async submitTask(options: TaskSubmitOptions): Promise<TaskSubmitResult> {
    // Validate inputs
    if (!options.repo) {
      throw new CloudCodingAgentError('Repository name is required', ErrorCode.SUBMIT_FAILED);
    }
    if (!options.prompt) {
      throw new CloudCodingAgentError('Task prompt is required', ErrorCode.SUBMIT_FAILED);
    }

    // Build command arguments
    const args = ['remote', 'new', '--repo', options.repo, '--session', options.prompt];

    // Add parallel flag if specified
    if (options.parallel && options.parallel > 1) {
      args.push('--parallel', options.parallel.toString());
    }

    // Execute CLI command with performance tracking
    let result: CliResult;
    try {
      result = await this.executeCli(args, undefined, 'Jules task submit');
    } catch (error) {
      throw new CloudCodingAgentError(
        `Failed to submit task: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.SUBMIT_FAILED,
        error,
      );
    }

    // Check if command succeeded
    if (!result.success) {
      throw new CloudCodingAgentError(
        `Jules CLI returned error: ${result.stderr || result.stdout}`,
        ErrorCode.SUBMIT_FAILED,
        { exitCode: result.exitCode, stderr: result.stderr },
      );
    }

    // Parse output to extract session ID
    const output = result.stdout + result.stderr;
    const sessionId = this.parseSessionId(output);

    if (!sessionId) {
      throw new CloudCodingAgentError(
        'Failed to parse session ID from Jules output',
        ErrorCode.PARSE_ERROR,
        { output },
      );
    }

    // Extract status and branch from output
    const status = this.parseStatus(output);
    const branch = this.parseBranch(output);

    return {
      sessionId,
      status,
      repo: options.repo,
      branch,
      message: `Task submitted successfully`,
      submittedAt: new Date().toISOString(),
    };
  }

  /**
   * Get task status
   *
   * Executes: jules remote status --session <id>
   *
   * Output parsing strategy:
   * - Extract session ID
   * - Parse status keywords: "Queued", "Running", "Completed", "Failed"
   * - Extract progress messages
   * - Extract PR URL if completed
   *
   * Example output:
   * ```
   * Session: ses_abc123
   * Repository: zah/dotfiles-vim
   * Status: Running
   * Branch: jules-ses_abc123
   * Progress: Running tests in VM...
   * ```
   *
   * @param sessionId - Unique task/session ID
   * @returns Task status information
   * @throws CloudCodingAgentError if status query fails
   */
  async getTaskStatus(sessionId: string): Promise<TaskStatusInfo> {
    // Validate session ID
    if (!sessionId) {
      throw new CloudCodingAgentError('Session ID is required', ErrorCode.INVALID_SESSION);
    }

    // Execute CLI command with performance tracking
    let result: CliResult;
    try {
      result = await this.executeCli(
        ['remote', 'status', '--session', sessionId],
        undefined,
        'Jules status query',
      );
    } catch (error) {
      throw new CloudCodingAgentError(
        `Failed to get task status: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.STATUS_FAILED,
        error,
      );
    }

    // Check if command succeeded
    if (!result.success) {
      // Check for "not found" or "invalid session" errors
      const errorMsg = (result.stderr || result.stdout).toLowerCase();
      if (errorMsg.includes('not found') || errorMsg.includes('invalid session')) {
        throw new CloudCodingAgentError(
          `Session not found: ${sessionId}`,
          ErrorCode.INVALID_SESSION,
          { sessionId },
        );
      }
      throw new CloudCodingAgentError(
        `Jules CLI returned error: ${result.stderr || result.stdout}`,
        ErrorCode.STATUS_FAILED,
        { exitCode: result.exitCode, stderr: result.stderr },
      );
    }

    // Parse output
    const output = result.stdout + result.stderr;
    const status = this.parseStatus(output);
    const repo = this.parseRepo(output);
    const branch = this.parseBranch(output);
    const prUrl = this.parsePrUrl(output);
    const progress = this.parseProgress(output);
    const error = this.parseError(output);

    return {
      sessionId,
      status,
      repo: repo || '',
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
   * Executes: jules remote list
   *
   * Output parsing strategy:
   * - Parse table or list format
   * - Extract session IDs, repos, status for each entry
   * - Handle empty list case
   *
   * Example output:
   * ```
   * Session          Repository           Status      Branch
   * ses_abc123       zah/dotfiles-vim     Running     jules-ses_abc123
   * ses_def456       torvalds/linux       Completed   jules-ses_def456
   * ```
   *
   * @returns Array of task list entries
   * @throws CloudCodingAgentError if listing fails
   */
  async listTasks(): Promise<TaskListEntry[]> {
    // Execute CLI command with performance tracking
    let result: CliResult;
    try {
      result = await this.executeCli(['remote', 'list'], undefined, 'Jules task list');
    } catch (error) {
      throw new CloudCodingAgentError(
        `Failed to list tasks: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.LIST_FAILED,
        error,
      );
    }

    // Check if command succeeded
    if (!result.success) {
      throw new CloudCodingAgentError(
        `Jules CLI returned error: ${result.stderr || result.stdout}`,
        ErrorCode.LIST_FAILED,
        { exitCode: result.exitCode, stderr: result.stderr },
      );
    }

    // Parse output
    const output = result.stdout + result.stderr;
    return this.parseTaskList(output);
  }

  /**
   * Pull results from completed task
   *
   * Executes: jules remote pull --session <id>
   *
   * Output parsing strategy:
   * - Extract branch name
   * - Extract PR URL
   * - Extract summary of changes
   * - Parse commit messages if available
   *
   * Example output:
   * ```
   * Session: ses_abc123
   * Repository: zah/dotfiles-vim
   * Branch: jules-ses_abc123
   * Pull Request: https://github.com/zah/dotfiles-vim/pull/42
   * Changes: Added vim-plug plugin manager
   * Files modified: .vimrc, plugins.vim
   * ```
   *
   * @param sessionId - Unique task/session ID
   * @returns Task results
   * @throws CloudCodingAgentError if pull fails
   */
  async pullResults(sessionId: string): Promise<TaskResults> {
    // Validate session ID
    if (!sessionId) {
      throw new CloudCodingAgentError('Session ID is required', ErrorCode.INVALID_SESSION);
    }

    // Execute CLI command with performance tracking
    let result: CliResult;
    try {
      result = await this.executeCli(
        ['remote', 'pull', '--session', sessionId],
        undefined,
        'Jules results pull',
      );
    } catch (error) {
      throw new CloudCodingAgentError(
        `Failed to pull results: ${error instanceof Error ? error.message : String(error)}`,
        ErrorCode.PULL_FAILED,
        error,
      );
    }

    // Check if command succeeded
    if (!result.success) {
      throw new CloudCodingAgentError(
        `Jules CLI returned error: ${result.stderr || result.stdout}`,
        ErrorCode.PULL_FAILED,
        { exitCode: result.exitCode, stderr: result.stderr },
      );
    }

    // Parse output
    const output = result.stdout + result.stderr;
    const repo = this.parseRepo(output);
    const branch = this.parseBranch(output);
    const prUrl = this.parsePrUrl(output);
    const changes = this.parseChanges(output);
    const commits = this.parseCommits(output);
    const filesModified = this.parseFilesModified(output);

    return {
      sessionId,
      repo: repo || '',
      branch,
      prUrl,
      changes,
      commits,
      filesModified,
      completedAt: new Date().toISOString(),
    };
  }

  // =============================================================================
  // Output Parsing Methods
  // =============================================================================

  /**
   * Parse session ID from output
   *
   * Looks for patterns like:
   * - "Session created: ses_abc123"
   * - "Session: ses_abc123"
   * - "Session ID: ses_abc123"
   * - Standalone session ID matching pattern (ses_XXXXX or similar)
   *
   * @param output - CLI output text
   * @returns Session ID or null if not found
   */
  private parseSessionId(output: string): string | null {
    // Try explicit patterns first
    const patterns = [
      /Session created:\s*([a-zA-Z0-9_-]+)/i,
      /Session:\s*([a-zA-Z0-9_-]+)/i,
      /Session ID:\s*([a-zA-Z0-9_-]+)/i,
      /session[_\s]+id[:\s]+([a-zA-Z0-9_-]+)/i,
    ];

    for (const pattern of patterns) {
      const match = output.match(pattern);
      if (match && match[1]) {
        return match[1];
      }
    }

    // Try to find session ID pattern (ses_XXXXX or similar)
    const sessionIdPattern = /\b(ses_[a-zA-Z0-9]+)\b/;
    const match = output.match(sessionIdPattern);
    if (match && match[1]) {
      return match[1];
    }

    // Generic alphanumeric ID pattern (last resort)
    const genericPattern = /\b([a-z0-9]{8,})\b/i;
    const genericMatch = output.match(genericPattern);
    if (genericMatch && genericMatch[1]) {
      return genericMatch[1];
    }

    return null;
  }

  /**
   * Parse task status from output
   *
   * Looks for status keywords: Queued, Running, Completed, Failed, Cancelled
   *
   * @param output - CLI output text
   * @returns Task status
   */
  private parseStatus(output: string): TaskStatus {
    const lowerOutput = output.toLowerCase();

    if (lowerOutput.includes('completed') || lowerOutput.includes('done')) {
      return 'completed' as TaskStatus;
    }
    if (lowerOutput.includes('running') || lowerOutput.includes('in progress')) {
      return 'running' as TaskStatus;
    }
    if (lowerOutput.includes('failed') || lowerOutput.includes('error')) {
      return 'failed' as TaskStatus;
    }
    if (lowerOutput.includes('cancelled') || lowerOutput.includes('canceled')) {
      return 'cancelled' as TaskStatus;
    }
    if (lowerOutput.includes('queued') || lowerOutput.includes('pending')) {
      return 'queued' as TaskStatus;
    }

    // Default to queued if no clear status found
    return 'queued' as TaskStatus;
  }

  /**
   * Parse repository from output
   *
   * Supports two output formats:
   * 1. Colon-separated format: "Repository: zah/dotfiles-vim" or "Repo: zah/dotfiles-vim"
   * 2. Table format: "ses_abc123   zah/dotfiles-vim   Running   jules-ses_abc123"
   *    (matches owner/repo pattern anywhere in the line)
   *
   * @param output - CLI output text
   * @returns Repository name or null
   */
  private parseRepo(output: string): string | null {
    // Strategy 1: Try colon-separated format first (explicit labels)
    const colonPatterns = [/Repository:\s*([a-zA-Z0-9_./-]+)/i, /Repo:\s*([a-zA-Z0-9_./-]+)/i];

    for (const pattern of colonPatterns) {
      const match = output.match(pattern);
      if (match && match[1]) {
        return match[1];
      }
    }

    // Strategy 2: Try table format - match owner/repo pattern (e.g., "user/repo-name")
    // This pattern looks for: alphanumeric + slash + alphanumeric (with dashes, dots, underscores)
    const repoMatch = output.match(/\b([a-zA-Z0-9_-]+\/[a-zA-Z0-9_.-]+)\b/);
    if (repoMatch) {
      return repoMatch[1];
    }

    return null;
  }

  /**
   * Parse branch name from output
   *
   * Supports two output formats:
   * 1. Colon-separated format: "Branch: jules-ses_abc123" or "Branch name: feature/xyz"
   * 2. Table format: "ses_abc123   zah/dotfiles-vim   Running   jules-ses_abc123"
   *    (matches branch patterns like jules-ses_*, feature/*, main, etc.)
   *
   * @param output - CLI output text
   * @returns Branch name or undefined
   */
  private parseBranch(output: string): string | undefined {
    // Strategy 1: Try colon-separated format first (explicit labels)
    const colonPatterns = [/Branch:\s*([a-zA-Z0-9_./-]+)/i, /Branch name:\s*([a-zA-Z0-9_./-]+)/i];

    for (const pattern of colonPatterns) {
      const match = output.match(pattern);
      if (match && match[1]) {
        const branch = match[1].trim();
        return branch !== 'N/A' ? branch : undefined;
      }
    }

    // Strategy 2: Try table format - look for branch-like patterns
    // Common patterns: jules-ses_*, feature/*, bugfix/*, main, master, develop, or contains ses_
    // We prioritize jules-ses_* and ses_* patterns as they're most specific to Jules
    const branchPatterns = [
      // Jules-specific branch patterns (most specific)
      /\b(jules-ses_[a-zA-Z0-9_-]+)\b/,
      // Branch patterns with ses_ (common in Jules)
      /\b([a-zA-Z0-9_-]*ses_[a-zA-Z0-9_-]+)\b/,
      // Common branch prefixes with slashes (feature/*, bugfix/*, etc.)
      /\b((?:feature|bugfix|hotfix|fix|refactor)\/[a-zA-Z0-9_-]+)\b/,
      // Standard branch names
      /\b(main|master|develop|staging|production)\b/,
    ];

    for (const pattern of branchPatterns) {
      const match = output.match(pattern);
      if (match && match[1]) {
        return match[1];
      }
    }

    return undefined;
  }

  /**
   * Parse pull request URL from output
   *
   * Looks for GitHub/GitLab PR/MR URLs
   *
   * @param output - CLI output text
   * @returns PR URL or undefined
   */
  private parsePrUrl(output: string): string | undefined {
    const patterns = [
      /Pull Request:\s*(https?:\/\/[^\s]+)/i,
      /PR:\s*(https?:\/\/[^\s]+)/i,
      /PR URL:\s*(https?:\/\/[^\s]+)/i,
      /(https?:\/\/github\.com\/[^/]+\/[^/]+\/pull\/\d+)/i,
      /(https?:\/\/gitlab\.com\/[^/]+\/[^/]+\/-\/merge_requests\/\d+)/i,
    ];

    for (const pattern of patterns) {
      const match = output.match(pattern);
      if (match && match[1]) {
        return match[1];
      }
    }

    return undefined;
  }

  /**
   * Parse progress message from output
   *
   * Looks for progress indicators in the output
   *
   * @param output - CLI output text
   * @returns Progress message or undefined
   */
  private parseProgress(output: string): string | undefined {
    const patterns = [/Progress:\s*(.+?)(?:\n|$)/i, /Status:\s*(.+?)(?:\n|$)/i];

    for (const pattern of patterns) {
      const match = output.match(pattern);
      if (match && match[1]) {
        return match[1].trim();
      }
    }

    return undefined;
  }

  /**
   * Parse error message from output
   *
   * Looks for error indicators in the output
   *
   * @param output - CLI output text
   * @returns Error message or undefined
   */
  private parseError(output: string): string | undefined {
    const patterns = [/Error:\s*(.+?)(?:\n|$)/i, /Failed:\s*(.+?)(?:\n|$)/i];

    for (const pattern of patterns) {
      const match = output.match(pattern);
      if (match && match[1]) {
        return match[1].trim();
      }
    }

    return undefined;
  }

  /**
   * Parse changes summary from output
   *
   * @param output - CLI output text
   * @returns Changes summary or undefined
   */
  private parseChanges(output: string): string | undefined {
    const patterns = [/Changes:\s*(.+?)(?:\n|$)/i, /Summary:\s*(.+?)(?:\n|$)/i];

    for (const pattern of patterns) {
      const match = output.match(pattern);
      if (match && match[1]) {
        return match[1].trim();
      }
    }

    return undefined;
  }

  /**
   * Parse commit messages from output
   *
   * @param output - CLI output text
   * @returns Array of commit messages or undefined
   */
  private parseCommits(output: string): string[] | undefined {
    const commits: string[] = [];

    // Look for commit messages in output
    const commitPattern = /Commit:\s*(.+?)(?:\n|$)/gi;
    let match;

    while ((match = commitPattern.exec(output)) !== null) {
      if (match[1]) {
        commits.push(match[1].trim());
      }
    }

    return commits.length > 0 ? commits : undefined;
  }

  /**
   * Parse files modified from output
   *
   * @param output - CLI output text
   * @returns Array of file paths or undefined
   */
  private parseFilesModified(output: string): string[] | undefined {
    const files: string[] = [];

    // Look for "Files modified:" line followed by file list
    // Note: Using non-greedy match with multiline and case-insensitive flags
    const filesPattern = /Files modified:\s*([\s\S]+?)(?:\n\n|$)/i;
    const match = output.match(filesPattern);

    if (match && match[1]) {
      // Split by comma or newline
      const fileList = match[1].split(/[,\n]/);
      for (const file of fileList) {
        const trimmed = file.trim();
        if (trimmed) {
          files.push(trimmed);
        }
      }
    }

    return files.length > 0 ? files : undefined;
  }

  /**
   * Parse task list from output
   *
   * Parses table or list format output from `jules remote list`
   *
   * @param output - CLI output text
   * @returns Array of task list entries
   */
  private parseTaskList(output: string): TaskListEntry[] {
    const tasks: TaskListEntry[] = [];

    // Handle empty list
    if (
      output.toLowerCase().includes('no sessions') ||
      output.toLowerCase().includes('no tasks') ||
      output.trim().length === 0
    ) {
      return tasks;
    }

    // Split output into lines
    const lines = output.split('\n');

    // Strategy 1: Parse table format
    // Look for lines with session IDs
    for (const line of lines) {
      // Skip empty lines and headers
      if (
        !line.trim() ||
        (line.toLowerCase().includes('session') && line.toLowerCase().includes('repository'))
      ) {
        continue;
      }

      // Try to extract session ID from line
      const sessionId = this.parseSessionId(line);
      if (!sessionId) {
        continue;
      }

      // Extract repo, status from same line
      const repo = this.parseRepo(line);
      const status = this.parseStatus(line);
      const branch = this.parseBranch(line);
      const prUrl = this.parsePrUrl(line);

      if (repo) {
        tasks.push({
          sessionId,
          repo,
          status,
          branch,
          prUrl,
        });
      }
    }

    // Strategy 2: If no table found, try block format
    // Each task is a block of lines
    if (tasks.length === 0) {
      let currentTask: Partial<TaskListEntry> = {};

      for (const line of lines) {
        const sessionId = this.parseSessionId(line);
        if (sessionId && !currentTask.sessionId) {
          currentTask.sessionId = sessionId;
        }

        const repo = this.parseRepo(line);
        if (repo && !currentTask.repo) {
          currentTask.repo = repo;
        }

        const status = this.parseStatus(line);
        if (status && !currentTask.status) {
          currentTask.status = status;
        }

        const branch = this.parseBranch(line);
        if (branch && !currentTask.branch) {
          currentTask.branch = branch;
        }

        const prUrl = this.parsePrUrl(line);
        if (prUrl && !currentTask.prUrl) {
          currentTask.prUrl = prUrl;
        }

        // Check if we have enough info for a complete task entry
        if (currentTask.sessionId && currentTask.repo && currentTask.status) {
          tasks.push({
            sessionId: currentTask.sessionId,
            repo: currentTask.repo,
            status: currentTask.status,
            branch: currentTask.branch,
            prUrl: currentTask.prUrl,
          });
          currentTask = {}; // Reset for next task
        }
      }
    }

    return tasks;
  }
}
