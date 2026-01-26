/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import * as fs from 'node:fs';
import * as path from 'node:path';
import * as yaml from 'js-yaml';
import type { ParsedScenario } from './scenario-types';
import { validateScenario } from './scenario-types';

/**
 * Error thrown when scenario loading or validation fails.
 */
export class ScenarioLoaderError extends Error {
  constructor(
    message: string,
    public readonly scenarioPath?: string,
  ) {
    super(message);
    this.name = 'ScenarioLoaderError';
  }
}

/**
 * Options for loading scenarios.
 */
export interface ScenarioLoaderOptions {
  /**
   * Whether to validate the scenario schema after loading.
   * Default: true
   */
  validate?: boolean;

  /**
   * Base directory for resolving relative scenario paths.
   * Default: process.cwd()
   */
  baseDir?: string;
}

/**
 * Loads a YAML scenario file from disk and parses it into a ParsedScenario object.
 *
 * This function mirrors the Rust scenario loading logic in the e2e-tests crate.
 * It reads YAML files using the same format as used by mock-agent and the
 * Rust test infrastructure.
 *
 * Example usage:
 * ```typescript
 * const scenario = await loadScenario('tests/scenarios/session/session_load_basic.yaml');
 * console.log(scenario.name); // "session_load_basic"
 * console.log(scenario.timeline.length); // number of timeline steps
 * ```
 *
 * @param scenarioPath - Path to the YAML scenario file (absolute or relative)
 * @param options - Optional loader configuration
 * @returns Promise resolving to the parsed scenario
 * @throws {ScenarioLoaderError} If file cannot be read or YAML is invalid
 */
export async function loadScenario(
  scenarioPath: string,
  options: ScenarioLoaderOptions = {},
): Promise<ParsedScenario> {
  const { validate = true, baseDir = process.cwd() } = options;

  // Resolve path (support both absolute and relative paths)
  const resolvedPath = path.isAbsolute(scenarioPath)
    ? scenarioPath
    : path.resolve(baseDir, scenarioPath);

  // Read file
  let fileContent: string;
  try {
    fileContent = await fs.promises.readFile(resolvedPath, 'utf-8');
  } catch (error) {
    throw new ScenarioLoaderError(
      `Failed to read scenario file: ${error instanceof Error ? error.message : String(error)}`,
      resolvedPath,
    );
  }

  // Parse YAML
  let parsed: unknown;
  try {
    parsed = yaml.load(fileContent);
  } catch (error) {
    throw new ScenarioLoaderError(
      `Failed to parse YAML: ${error instanceof Error ? error.message : String(error)}`,
      resolvedPath,
    );
  }

  // Validate schema if requested
  if (validate) {
    if (!validateScenario(parsed)) {
      throw new ScenarioLoaderError('Scenario validation failed: invalid schema', resolvedPath);
    }
  }

  return parsed as ParsedScenario;
}

/**
 * Loads a scenario synchronously.
 *
 * This is useful for test setup code that runs outside of async contexts.
 * Use loadScenario() for async code.
 *
 * @param scenarioPath - Path to the YAML scenario file
 * @param options - Optional loader configuration
 * @returns The parsed scenario
 * @throws {ScenarioLoaderError} If file cannot be read or YAML is invalid
 */
export function loadScenarioSync(
  scenarioPath: string,
  options: ScenarioLoaderOptions = {},
): ParsedScenario {
  const { validate = true, baseDir = process.cwd() } = options;

  // Resolve path
  const resolvedPath = path.isAbsolute(scenarioPath)
    ? scenarioPath
    : path.resolve(baseDir, scenarioPath);

  // Read file
  let fileContent: string;
  try {
    fileContent = fs.readFileSync(resolvedPath, 'utf-8');
  } catch (error) {
    throw new ScenarioLoaderError(
      `Failed to read scenario file: ${error instanceof Error ? error.message : String(error)}`,
      resolvedPath,
    );
  }

  // Parse YAML
  let parsed: unknown;
  try {
    parsed = yaml.load(fileContent);
  } catch (error) {
    throw new ScenarioLoaderError(
      `Failed to parse YAML: ${error instanceof Error ? error.message : String(error)}`,
      resolvedPath,
    );
  }

  // Validate schema if requested
  if (validate) {
    if (!validateScenario(parsed)) {
      throw new ScenarioLoaderError('Scenario validation failed: invalid schema', resolvedPath);
    }
  }

  return parsed as ParsedScenario;
}

/**
 * Finds all scenario files in a directory (recursively).
 *
 * This is useful for discovering scenarios in the tests/scenarios/ directory.
 *
 * Example usage:
 * ```typescript
 * const scenarios = await findScenarios('tests/scenarios');
 * // Returns: ['tests/scenarios/session/session_load_basic.yaml', ...]
 * ```
 *
 * @param directory - Directory to search for scenario files
 * @param pattern - Optional glob pattern for filtering (default: "**\/*.yaml")
 * @returns Promise resolving to array of absolute file paths
 */
export async function findScenarios(directory: string, _pattern = '**/*.yaml'): Promise<string[]> {
  const files: string[] = [];

  async function walk(dir: string) {
    const entries = await fs.promises.readdir(dir, { withFileTypes: true });

    for (const entry of entries) {
      const fullPath = path.join(dir, entry.name);

      if (entry.isDirectory()) {
        await walk(fullPath);
      } else if (entry.isFile() && (entry.name.endsWith('.yaml') || entry.name.endsWith('.yml'))) {
        files.push(fullPath);
      }
    }
  }

  await walk(directory);
  return files;
}

/**
 * Loads all scenarios from a directory.
 *
 * This is a convenience function that combines findScenarios() and loadScenario().
 *
 * Example usage:
 * ```typescript
 * const scenarios = await loadScenariosFromDir('tests/scenarios/session');
 * console.log(scenarios.length); // number of scenarios loaded
 * ```
 *
 * @param directory - Directory containing scenario files
 * @param options - Optional loader configuration
 * @returns Promise resolving to array of parsed scenarios
 */
export async function loadScenariosFromDir(
  directory: string,
  options: ScenarioLoaderOptions = {},
): Promise<ParsedScenario[]> {
  const files = await findScenarios(directory);
  return Promise.all(files.map(file => loadScenario(file, options)));
}
