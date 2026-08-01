/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { spawn } from 'node:child_process';
import * as net from 'node:net';
import * as path from 'node:path';

/**
 * Options for spawning mock-agent.
 */
export interface MockAgentOptions {
  /**
   * Path to the scenario YAML file.
   * Required for mock-agent to know what to playback.
   */
  scenarioPath: string;

  /**
   * Port for mock-agent HTTP server.
   * If not provided, a random available port is allocated.
   */
  port?: number;

  /**
   * Working directory for mock-agent process.
   * Default: process.cwd()
   */
  workingDir?: string;

  /**
   * Timeout for process startup in milliseconds.
   * Default: 5000 (5 seconds)
   */
  startupTimeout?: number;

  /**
   * Whether to capture stdout/stderr for debugging.
   * Default: false
   */
  captureOutput?: boolean;

  /**
   * Path to mock-agent binary.
   * Default: searches in PATH and common locations
   */
  binaryPath?: string;
}

/**
 * Handle for a running mock-agent process.
 */
export interface MockAgentHandle {
  /** Process ID */
  pid: number;

  /** Port the server is listening on */
  port: number;

  /** Base URL for HTTP requests */
  baseUrl: string;

  /** Captured stdout (if captureOutput was enabled) */
  stdout: string[];

  /** Captured stderr (if captureOutput was enabled) */
  stderr: string[];

  /**
   * Kills the mock-agent process.
   * @returns Promise that resolves when process has exited
   */
  kill(): Promise<void>;

  /**
   * Checks if the process is still running.
   */
  isAlive(): boolean;
}

/**
 * Finds the mock-agent binary.
 *
 * Searches in:
 * 1. options.binaryPath (if provided)
 * 2. ./bin/mock-agent (relative to repo root)
 * 3. PATH environment variable
 *
 * @param options - Options containing optional binaryPath
 * @returns Absolute path to mock-agent binary
 * @throws {Error} If binary cannot be found
 */
export function findMockAgentBinary(options?: Pick<MockAgentOptions, 'binaryPath'>): string {
  // If explicit path provided, use it
  if (options?.binaryPath) {
    return path.resolve(options.binaryPath);
  }

  // Check common locations relative to project root
  const repoRoot = path.resolve(__dirname, '../../../../../..');
  // Honor CARGO_TARGET_DIR (the devshell relocates the build dir out of tree).
  const targetDir = process.env['CARGO_TARGET_DIR'] ?? path.join(repoRoot, 'target');
  const commonPaths = [
    path.join(repoRoot, 'bin/mock-agent'),
    path.join(targetDir, 'debug/mock-agent'),
    path.join(targetDir, 'release/mock-agent'),
  ];

  for (const candidate of commonPaths) {
    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const fs = require('node:fs');
      if (fs.existsSync(candidate)) {
        return candidate;
      }
    } catch {
      // Continue to next candidate
    }
  }

  // Fall back to PATH lookup
  return 'mock-agent';
}

/**
 * Allocates an available port by binding to port 0 and letting the OS choose.
 *
 * @returns Promise resolving to available port number
 */
export async function allocatePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = net.createServer();

    server.listen(0, () => {
      const address = server.address();
      if (address && typeof address !== 'string') {
        const port = address.port;
        server.close(() => resolve(port));
      } else {
        server.close(() => reject(new Error('Failed to allocate port')));
      }
    });

    server.on('error', error => {
      reject(error);
    });
  });
}

/**
 * Spawns a mock-agent process with the given scenario.
 *
 * This function:
 * 1. Finds the mock-agent binary
 * 2. Allocates a port (if not provided)
 * 3. Spawns the process with scenario argument
 * 4. Waits for the HTTP server to start
 * 5. Returns a handle for controlling the process
 *
 * Example usage:
 * ```typescript
 * const agent = await spawnMockAgent({
 *   scenarioPath: 'tests/scenarios/session/session_load_basic.yaml',
 *   captureOutput: true,
 * });
 *
 * try {
 *   // Make HTTP requests to agent.baseUrl
 *   const response = await fetch(`${agent.baseUrl}/api/v1/sessions`);
 *   console.log(await response.json());
 * } finally {
 *   // Always clean up
 *   await agent.kill();
 * }
 * ```
 *
 * @param options - Configuration for mock-agent process
 * @returns Promise resolving to mock-agent handle
 * @throws {Error} If process fails to start or times out
 */
export async function spawnMockAgent(options: MockAgentOptions): Promise<MockAgentHandle> {
  const {
    scenarioPath,
    port: providedPort,
    workingDir = process.cwd(),
    startupTimeout = 5000,
    captureOutput = false,
    binaryPath,
  } = options;

  // Find binary
  const binary = findMockAgentBinary(binaryPath !== undefined ? { binaryPath } : undefined);

  // Allocate port if not provided
  const port = providedPort ?? (await allocatePort());

  // Resolve scenario path
  const resolvedScenarioPath = path.resolve(workingDir, scenarioPath);

  // Spawn process
  const args = ['--scenario', resolvedScenarioPath, '--port', String(port)];

  const proc = spawn(binary, args, {
    cwd: workingDir,
    stdio: captureOutput ? 'pipe' : 'ignore',
  });

  // Capture output if enabled
  const stdout: string[] = [];
  const stderr: string[] = [];

  if (captureOutput && proc.stdout && proc.stderr) {
    proc.stdout.on('data', data => stdout.push(data.toString()));
    proc.stderr.on('data', data => stderr.push(data.toString()));
  }

  // Wait for process to start and server to be ready
  await waitForServer(`http://localhost:${port}`, startupTimeout);

  // Create handle
  const handle: MockAgentHandle = {
    pid: proc.pid!,
    port,
    baseUrl: `http://localhost:${port}`,
    stdout,
    stderr,

    async kill() {
      return new Promise((resolve, reject) => {
        if (!proc.pid) {
          resolve();
          return;
        }

        proc.once('exit', () => resolve());
        proc.once('error', reject);

        // Try graceful shutdown first
        proc.kill('SIGTERM');

        // Force kill after 2 seconds
        setTimeout(() => {
          if (proc.pid) {
            proc.kill('SIGKILL');
          }
        }, 2000);
      });
    },

    isAlive() {
      return proc.pid !== undefined && !proc.killed;
    },
  };

  return handle;
}

/**
 * Waits for an HTTP server to become available.
 *
 * @param url - URL to check
 * @param timeout - Maximum time to wait in milliseconds
 * @returns Promise that resolves when server is ready
 * @throws {Error} If timeout is reached
 */
async function waitForServer(url: string, timeout: number): Promise<void> {
  const startTime = Date.now();

  while (Date.now() - startTime < timeout) {
    try {
      const response = await fetch(`${url}/health`, { signal: AbortSignal.timeout(500) });
      if (response.ok) {
        return;
      }
    } catch {
      // Server not ready yet, retry
      await new Promise(resolve => setTimeout(resolve, 100));
    }
  }

  throw new Error(`Mock-agent server failed to start within ${timeout}ms`);
}

/**
 * Convenience function to spawn mock-agent, run a test function, and clean up.
 *
 * This is useful for tests that need a mock-agent instance:
 *
 * ```typescript
 * await withMockAgent({ scenarioPath: '...' }, async (agent) => {
 *   const response = await fetch(`${agent.baseUrl}/api/v1/sessions`);
 *   expect(response.ok).toBe(true);
 * });
 * // mock-agent automatically cleaned up
 * ```
 *
 * @param options - Mock-agent options
 * @param testFn - Test function that receives the agent handle
 * @returns Promise resolving to test function result
 */
export async function withMockAgent<T>(
  options: MockAgentOptions,
  testFn: (agent: MockAgentHandle) => Promise<T>,
): Promise<T> {
  const agent = await spawnMockAgent(options);

  try {
    return await testFn(agent);
  } finally {
    await agent.kill();
  }
}
