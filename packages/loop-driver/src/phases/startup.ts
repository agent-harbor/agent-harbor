/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Start-Up Agent implementation for the Long-Horizon Loop Driver.
 *
 * The Start-Up Agent is the first phase of task execution. It analyzes the
 * user's task prompt and repository context to select the optimal execution
 * strategy (ONE_OFF, PLANNING, RESEARCH, CUSTOM, or SPEC_WRITING).
 *
 * Key responsibilities:
 * 1. Analyze task complexity and requirements
 * 2. Examine repository structure and existing infrastructure
 * 3. Select the most appropriate execution strategy
 * 4. Provide strategy-specific hints (milestones, research questions, etc.)
 *
 * The agent outputs a StartupDecision which guides the rest of the loop execution.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md - Execution strategies section
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M14 milestone
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import { ApiClient, type CreateTaskRequest } from '@agent-harbor/rest-client';
import { collectSessionEvents, type SessionEvent } from '@agent-harbor/sse-client';
import type { LoopConfig, StartupDecision } from '../types.js';
import { StartupDecisionSchema } from '../types.js';
import { parseAcpCmd } from '../strategies/utils.js';
import type { DumpRecorder } from '../dump/recorder.js';
import {
  buildStartupPrompt,
  buildMinimalRepositoryContext,
  suggestStrategy,
  type RepositoryContext,
} from '../prompts/startup-prompt.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Options for the Start-Up Agent.
 */
export interface StartupAgentOptions {
  /** API client for REST API calls */
  apiClient: ApiClient;

  /** Loop configuration */
  config: LoopConfig;

  /** Optional dump recorder for capturing agent activity */
  recorder?: DumpRecorder | undefined;

  /** Optional pre-scanned repository context */
  repoContext?: RepositoryContext | undefined;

  /** Custom loop driver code to include in prompt (optional) */
  loopDriverCode?: string | undefined;

  /** Timeout for the startup agent session in milliseconds */
  timeoutMs?: number | undefined;
}

/**
 * Result from the Start-Up Agent execution.
 */
export interface StartupAgentResult {
  /** The strategy decision made by the agent */
  decision: StartupDecision;

  /** Session ID of the startup agent session */
  sessionId: string;

  /** Raw JSON output from the agent (before parsing) */
  rawOutput: string;

  /** Duration of the startup agent session in milliseconds */
  durationMs: number;
}

/**
 * Error thrown when the Start-Up Agent fails.
 */
export class StartupAgentError extends Error {
  public readonly startupCause?: Error | undefined;
  public readonly sessionId?: string | undefined;

  constructor(message: string, cause?: Error, sessionId?: string) {
    super(message);
    this.name = 'StartupAgentError';
    this.startupCause = cause;
    this.sessionId = sessionId;
  }
}

// =============================================================================
// Start-Up Agent Implementation
// =============================================================================

/**
 * Start-Up Agent class.
 *
 * Analyzes tasks and selects the optimal execution strategy by:
 * 1. Building a cache-optimized prompt with strategy documentation
 * 2. Creating an agent session via the REST API
 * 3. Waiting for the agent to complete and write its decision
 * 4. Parsing and validating the agent's JSON output
 *
 * @example
 * ```typescript
 * const agent = new StartupAgent({
 *   apiClient,
 *   config: loopConfig,
 *   recorder: dumpRecorder,
 * });
 *
 * const result = await agent.execute();
 * console.log('Selected strategy:', result.decision.strategy);
 * ```
 */
export class StartupAgent {
  private readonly apiClient: ApiClient;
  private readonly config: LoopConfig;
  private readonly recorder: DumpRecorder | undefined;
  private readonly repoContext: RepositoryContext | undefined;
  private readonly loopDriverCode: string | undefined;
  private readonly timeoutMs: number;

  /**
   * Creates a new Start-Up Agent instance.
   *
   * @param options - Agent configuration options
   */
  constructor(options: StartupAgentOptions) {
    this.apiClient = options.apiClient;
    this.config = options.config;
    this.recorder = options.recorder;
    this.repoContext = options.repoContext;
    this.loopDriverCode = options.loopDriverCode;
    this.timeoutMs = options.timeoutMs ?? options.config.sessionTimeoutMs;
  }

  /**
   * Executes the Start-Up Agent.
   *
   * Launches an agent session that analyzes the task and selects
   * the optimal execution strategy.
   *
   * @returns Start-Up Agent result with strategy decision
   * @throws StartupAgentError if the agent fails or produces invalid output
   */
  async execute(): Promise<StartupAgentResult> {
    const startTime = Date.now();

    // Build the prompt
    const repoContext = this.repoContext ?? (await this.scanRepositoryContext());
    const prompt = buildStartupPrompt({
      taskPrompt: this.config.prompt,
      repoContext,
      loopDriverCode: this.loopDriverCode,
    });

    // Create task request
    const taskRequest = this.createTaskRequest(prompt);

    // Record API request if dump is enabled
    if (this.recorder) {
      await this.recorder.recordApiRequest({
        method: 'POST',
        url: '/tasks',
        body: taskRequest,
      });
    }

    // Create the task/session
    let response;
    try {
      response = await this.apiClient.createTask(taskRequest);
    } catch (error) {
      throw new StartupAgentError(
        'Failed to create Start-Up Agent session',
        error instanceof Error ? error : undefined,
      );
    }

    // Record API response
    if (this.recorder) {
      await this.recorder.recordApiResponse({
        method: 'POST',
        url: '/tasks',
        status: 200,
        body: response,
      });
    }

    const sessionId = response.session_ids[0];
    if (!sessionId) {
      throw new StartupAgentError('No session ID returned from task creation');
    }

    // Record session start
    let sessionDir: string | undefined;
    if (this.recorder) {
      sessionDir = await this.recorder.startSession(sessionId, 'startup', 0);
      await this.recorder.recordSessionPrompt(sessionDir, prompt);
    }

    // Wait for session completion while collecting events
    const eventsUrl = this.apiClient.getSessionEventsUrl(sessionId);

    let events;
    let finalStatus: string;
    try {
      events = await collectSessionEvents(eventsUrl, this.timeoutMs);
      // Find the final status event
      const statusEvents = events.filter(e => e.type === 'status');
      const lastStatusEvent = statusEvents[statusEvents.length - 1];
      finalStatus = lastStatusEvent?.status ?? 'unknown';
    } catch (error) {
      throw new StartupAgentError(
        'Start-Up Agent session timed out or failed',
        error instanceof Error ? error : undefined,
        sessionId,
      );
    }

    // Record all SSE events
    if (this.recorder) {
      for (const event of events) {
        await this.recorder.recordSseEvent(event);
        if (sessionDir) {
          await this.recorder.recordSessionTranscriptEvent(sessionDir, event);
        }
      }
    }

    // Check for successful completion
    if (finalStatus !== 'completed') {
      if (this.recorder && sessionDir) {
        await this.recorder.endSession(sessionDir, {
          sessionId,
          role: 'startup',
          iteration: 0,
          status: finalStatus,
          startedAt: new Date(startTime).toISOString(),
          endedAt: new Date().toISOString(),
          error: `Session ended with status: ${finalStatus}`,
        });
      }
      throw new StartupAgentError(
        `Start-Up Agent session ended with status: ${finalStatus}`,
        undefined,
        sessionId,
      );
    }

    // Read the decision file from the workspace.
    // The agent writes to /tmp/startup_decision.json which we need to read.
    // If the file doesn't exist (e.g., mock-agent scenario playback where file
    // writes go through ACP protocol and may not land on the expected path),
    // fall back to parsing the strategy from SSE event content.
    let parsedDecision;
    try {
      parsedDecision = await this.readAndParseDecision(sessionId);
    } catch (fileError) {
      // Try parsing strategy from SSE event text content
      const strategyFromEvents = this.parseStrategyFromEvents(events);
      if (strategyFromEvents) {
        console.log(`[LoopDriver] Parsed strategy from SSE events: ${strategyFromEvents.strategy}`);
        parsedDecision = {
          decision: strategyFromEvents,
          sessionId,
          rawOutput: JSON.stringify(strategyFromEvents),
          durationMs: Date.now() - startTime,
        };
      } else {
        throw fileError;
      }
    }

    // Calculate duration
    const finalDurationMs = Date.now() - startTime;

    // Record session end
    if (this.recorder && sessionDir) {
      await this.recorder.endSession(sessionDir, {
        sessionId,
        role: 'startup',
        iteration: 0,
        status: 'completed',
        startedAt: new Date(startTime).toISOString(),
        endedAt: new Date().toISOString(),
      });

      // Record the startup decision
      await this.recorder.recordStartupDecision(parsedDecision.decision);
    }

    // Return the result with calculated duration
    return {
      ...parsedDecision,
      durationMs: finalDurationMs,
    };
  }

  /**
   * Runs strategy suggestion heuristics without launching an agent.
   *
   * This is a quick, local analysis that can provide hints about
   * the likely strategy. Useful for testing or when agent execution
   * is not available.
   *
   * @returns Strategy suggestion or null if no strong match
   */
  suggestStrategyLocally(): ReturnType<typeof suggestStrategy> {
    return suggestStrategy(this.config.prompt);
  }

  // ===========================================================================
  // Private Methods
  // ===========================================================================

  /**
   * Creates a task request for the Start-Up Agent session.
   *
   * @param prompt - The full startup prompt
   * @returns Task creation request
   */
  private createTaskRequest(prompt: string): CreateTaskRequest {
    return {
      prompt,
      repo: {
        mode: 'none', // Workspace is provided via workspace_path
      },
      runtime: {
        type: 'local',
      },
      agents: [
        {
          type: this.config.agentType,
          version: 'latest',
          settings: {
            model: this.config.model,
          },
          ...(this.config.acpAgentCmd
            ? {
                acpStdioLaunchCommand: (() => {
                  const parsed = parseAcpCmd(this.config.acpAgentCmd);
                  return { ...parsed, args: [...parsed.args, '--role', 'manager_agent'] };
                })(),
              }
            : {}),
        },
      ],
      workspace_path: this.config.workspace,
      working_copy_mode: this.config.workingCopyMode,
      output: {
        format: 'stream-json',
        flavor: 'ah',
        nonInteractive: true,
      },
      ...(this.config.llmProvider
        ? {
            llmProvider: {
              ...this.config.llmProvider,
              apiKey: this.config.llmProvider.apiKey.startsWith('test-key-')
                ? 'test-key-manager_agent'
                : this.config.llmProvider.apiKey,
            },
          }
        : {}),
      ...(this.config.parentSessionId ? { parentSessionId: this.config.parentSessionId } : {}),
      labels: {
        'loop-driver': 'true',
        role: 'startup',
      },
    };
  }

  /**
   * Scans the repository to build context for the prompt.
   *
   * @returns Repository context
   */
  private async scanRepositoryContext(): Promise<RepositoryContext> {
    const workspace = this.config.workspace;
    const context = buildMinimalRepositoryContext(workspace);

    try {
      // Try to detect languages and frameworks
      const files = await this.listTopLevelFiles(workspace);

      // Detect languages based on file extensions and config files
      const languageIndicators: Record<string, string[]> = {
        TypeScript: ['.ts', '.tsx', 'tsconfig.json'],
        JavaScript: ['.js', '.jsx', 'package.json'],
        Python: ['.py', 'pyproject.toml', 'requirements.txt', 'setup.py'],
        Rust: ['.rs', 'Cargo.toml'],
        Go: ['.go', 'go.mod'],
        Java: ['.java', 'pom.xml', 'build.gradle'],
        C: ['.c', '.h', 'Makefile'],
        'C++': ['.cpp', '.hpp', '.cc', 'CMakeLists.txt'],
      };

      const detectedLanguages = new Set<string>();
      for (const [lang, indicators] of Object.entries(languageIndicators)) {
        for (const indicator of indicators) {
          if (files.some(f => f.endsWith(indicator) || f === indicator)) {
            detectedLanguages.add(lang);
            break;
          }
        }
      }
      context.languages = Array.from(detectedLanguages);

      // Detect frameworks
      const frameworkIndicators: Record<string, string[]> = {
        React: ['react', 'next.config', '.jsx', '.tsx'],
        Vue: ['vue.config', '.vue'],
        Angular: ['angular.json', '@angular'],
        Express: ['express'],
        Fastify: ['fastify'],
        Django: ['django', 'manage.py'],
        Flask: ['flask'],
        Tokio: ['tokio'],
        Actix: ['actix'],
      };

      const detectedFrameworks = new Set<string>();

      // Check package.json for dependencies
      const packageJsonPath = path.join(workspace, 'package.json');
      try {
        const packageJson = JSON.parse(await fs.readFile(packageJsonPath, 'utf-8'));
        const allDeps = {
          ...packageJson.dependencies,
          ...packageJson.devDependencies,
        };
        for (const [framework, indicators] of Object.entries(frameworkIndicators)) {
          for (const indicator of indicators) {
            if (Object.keys(allDeps).some(dep => dep.includes(indicator))) {
              detectedFrameworks.add(framework);
              break;
            }
          }
        }
      } catch {
        // package.json doesn't exist or is invalid
      }

      // Check for Cargo.toml dependencies
      const cargoPath = path.join(workspace, 'Cargo.toml');
      try {
        const cargoContent = await fs.readFile(cargoPath, 'utf-8');
        if (cargoContent.includes('tokio')) detectedFrameworks.add('Tokio');
        if (cargoContent.includes('actix')) detectedFrameworks.add('Actix-web');
        if (cargoContent.includes('axum')) detectedFrameworks.add('Axum');
      } catch {
        // Cargo.toml doesn't exist
      }

      context.frameworks = Array.from(detectedFrameworks);

      // Find status files
      const statusFiles = files.filter(f => f.endsWith('.status.org'));
      context.statusFiles = statusFiles;

      // Build structure summary
      const summary = await this.buildStructureSummary(workspace, files);
      context.structure = summary;

      // Detect patterns
      const patterns: string[] = [];
      if (files.includes('lerna.json') || files.includes('pnpm-workspace.yaml')) {
        patterns.push('Monorepo');
      }
      if (files.includes('docker-compose.yml') || files.includes('docker-compose.yaml')) {
        patterns.push('Docker Compose');
      }
      if (files.includes('.devcontainer')) {
        patterns.push('Dev Container');
      }
      if (files.includes('Dockerfile')) {
        patterns.push('Docker');
      }
      if (files.includes('.github')) {
        patterns.push('GitHub Actions');
      }
      context.patterns = patterns;
    } catch (error) {
      // If scanning fails, return minimal context
      console.warn('Failed to scan repository context:', error);
    }

    return context;
  }

  /**
   * Lists top-level files in the workspace.
   *
   * @param workspace - Workspace directory path
   * @returns Array of file and directory names
   */
  private async listTopLevelFiles(workspace: string): Promise<string[]> {
    try {
      const entries = await fs.readdir(workspace, { withFileTypes: true });
      return entries.map(e => e.name);
    } catch {
      return [];
    }
  }

  /**
   * Builds a structure summary for the repository.
   *
   * @param workspace - Workspace directory path
   * @param files - Top-level file names
   * @returns Structure summary string
   */
  private async buildStructureSummary(workspace: string, files: string[]): Promise<string> {
    const lines: string[] = [`Workspace: ${workspace}`, '', 'Top-level contents:'];

    // Sort files: directories first, then files
    const dirs: string[] = [];
    const regularFiles: string[] = [];

    for (const file of files) {
      const filePath = path.join(workspace, file);
      try {
        const stat = await fs.stat(filePath);
        if (stat.isDirectory()) {
          dirs.push(file + '/');
        } else {
          regularFiles.push(file);
        }
      } catch {
        regularFiles.push(file);
      }
    }

    dirs.sort();
    regularFiles.sort();

    for (const dir of dirs) {
      lines.push(`  ${dir}`);
    }
    for (const file of regularFiles) {
      lines.push(`  ${file}`);
    }

    return lines.join('\n');
  }

  /**
   * Reads and parses the decision file from the agent output.
   *
   * The agent writes its decision to /tmp/startup_decision.json.
   * We need to retrieve this file from the session workspace.
   *
   * @param sessionId - Session ID
   * @returns Parsed startup decision
   */
  /**
   * Attempt to parse the startup strategy from SSE event content.
   * Looks for JSON blocks or "Strategy: PLANNING" patterns in event text.
   */
  private parseStrategyFromEvents(events: SessionEvent[]): StartupDecision | null {
    const strategies = ['ONE_OFF', 'PLANNING', 'RESEARCH', 'CUSTOM', 'SPEC_WRITING'] as const;

    for (const event of events) {
      // Check log/thought/status events for content
      const ev = event as unknown as Record<string, unknown>;
      // SSE events may serialize string fields as byte arrays (SSZ encoding).
      // Decode them to text before pattern matching.
      const decodeField = (val: unknown): string => {
        if (typeof val === 'string') return val;
        if (Array.isArray(val)) {
          // Byte array → UTF-8 string
          try {
            return new TextDecoder().decode(new Uint8Array(val as number[]));
          } catch { return ''; }
        }
        return val ? String(val) : '';
      };
      const content =
        decodeField(ev['message']) ||
        decodeField(ev['thought']) ||
        decodeField(ev['content']);

      if (!content) continue;

      // Try to find JSON block with strategy
      const jsonMatch = content.match(/\{[\s\S]*"strategy"\s*:\s*"(\w+)"[\s\S]*\}/);
      if (jsonMatch) {
        try {
          const parsed = JSON.parse(jsonMatch[0]);
          const validation = StartupDecisionSchema.safeParse(parsed);
          if (validation.success) {
            return validation.data;
          }
        } catch { /* not valid JSON, continue */ }
      }

      // Try "Strategy: PLANNING" pattern
      for (const s of strategies) {
        if (content.includes(`Strategy: ${s}`) || content.includes(`strategy: ${s}`)) {
          return {
            strategy: s as StartupDecision['strategy'],
            reasoning: `Parsed from SSE event content: ${content.slice(0, 200)}`,
          };
        }
      }
    }

    return null;
  }

  private async readAndParseDecision(sessionId: string): Promise<{
    decision: StartupDecision;
    sessionId: string;
    rawOutput: string;
    durationMs: number;
  }> {
    // The decision file is written to /tmp/startup_decision.json in the workspace
    // For in_place mode, this is the actual /tmp directory
    // For other modes, it would be within the isolated workspace

    const decisionPath = '/tmp/startup_decision.json';
    let rawOutput: string;

    try {
      rawOutput = await fs.readFile(decisionPath, 'utf-8');
    } catch (error) {
      // Try reading from the workspace's /tmp equivalent
      const workspaceDecisionPath = path.join(
        this.config.workspace,
        '.ah',
        'startup_decision.json',
      );
      try {
        rawOutput = await fs.readFile(workspaceDecisionPath, 'utf-8');
      } catch {
        throw new StartupAgentError(
          `Failed to read startup decision file from ${decisionPath} or ${workspaceDecisionPath}`,
          error instanceof Error ? error : undefined,
          sessionId,
        );
      }
    }

    // Parse the JSON
    let parsedJson: unknown;
    try {
      parsedJson = JSON.parse(rawOutput);
    } catch (error) {
      throw new StartupAgentError(
        `Failed to parse startup decision as JSON: ${error instanceof Error ? error.message : 'Unknown error'}`,
        error instanceof Error ? error : undefined,
        sessionId,
      );
    }

    // Validate against schema
    const parseResult = StartupDecisionSchema.safeParse(parsedJson);
    if (!parseResult.success) {
      const errorDetails = parseResult.error.issues
        .map(issue => `${issue.path.map(String).join('.')}: ${issue.message}`)
        .join(', ');
      throw new StartupAgentError(
        `Invalid startup decision format: ${errorDetails}`,
        undefined,
        sessionId,
      );
    }

    // Convert to StartupDecision type ensuring optional properties are handled
    const decision: StartupDecision = {
      strategy: parseResult.data.strategy,
      reasoning: parseResult.data.reasoning,
      planningHints: parseResult.data.planningHints,
      researchQuestions: parseResult.data.researchQuestions,
      customLoopConfig: parseResult.data.customLoopConfig,
      specWritingConfig: parseResult.data.specWritingConfig,
    };

    return {
      decision,
      sessionId,
      rawOutput,
      durationMs: 0, // Will be set by caller
    };
  }
}

/**
 * Creates a new Start-Up Agent instance.
 *
 * @param options - Agent configuration options
 * @returns Configured Start-Up Agent
 */
export function createStartupAgent(options: StartupAgentOptions): StartupAgent {
  return new StartupAgent(options);
}

/**
 * Executes the Start-Up Agent with default configuration.
 *
 * Convenience function for simple use cases.
 *
 * @param config - Loop configuration
 * @param apiClient - API client
 * @returns Start-Up Agent result
 */
export async function executeStartupAgent(
  config: LoopConfig,
  apiClient: ApiClient,
): Promise<StartupAgentResult> {
  const agent = new StartupAgent({ apiClient, config });
  return agent.execute();
}
