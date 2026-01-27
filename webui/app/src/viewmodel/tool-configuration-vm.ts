/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M18: Tool Configuration Panel ViewModel
 *
 * Pure presentation ViewModel for configuring which tools are available to the AI agent.
 * Manages tool dependencies (enabling tool A automatically enables required tools B and C),
 * custom tool sets, and validation logic.
 *
 * **Architecture Pattern**: This is a pure ViewModel with deterministic dependency graph
 * resolution. All logic (dependency resolution, tool set management, categorization,
 * validation) is synchronous state management. Can be tested entirely without browser
 * or TestClock.
 *
 * **Usage**:
 * ```typescript
 * const toolConfig = new ToolConfigurationVM({
 *   availableTools: [
 *     { name: 'read', category: 'file', dependencies: [], description: 'Read files' },
 *     { name: 'edit', category: 'file', dependencies: ['read'], description: 'Edit files' },
 *   ],
 *   onEnabledToolsChange: (enabledTools) => updateAgentConfig(enabledTools),
 *   defaultEnabledTools: ['read'],
 * });
 *
 * toolConfig.enableTool('edit'); // Auto-enables 'read' dependency
 * toolConfig.disableTool('read'); // Auto-disables 'edit' (dependent)
 * toolConfig.saveToolSet('my_config'); // Save current configuration
 * toolConfig.loadToolSet('my_config'); // Restore configuration
 * ```
 */

/**
 * Tool categories for grouping related tools.
 */
export type ToolCategory = 'file' | 'search' | 'execution' | 'network' | 'other';

/**
 * Represents a tool available to the AI agent.
 */
export interface Tool {
  /** Unique tool identifier */
  name: string;
  /** Tool category for grouping */
  category: ToolCategory;
  /** List of tool names this tool depends on */
  dependencies: string[];
  /** Human-readable description */
  description: string;
}

/**
 * Configuration for the tool configuration panel.
 */
export interface ToolConfigurationConfig {
  /** List of all available tools */
  availableTools: Tool[];
  /** Callback when enabled tools change */
  onEnabledToolsChange: (enabledTools: string[]) => void;
  /** Default set of enabled tools */
  defaultEnabledTools?: string[];
}

/**
 * Saved tool set configuration.
 */
interface ToolSet {
  /** Name of the tool set */
  name: string;
  /** List of enabled tool names */
  enabledTools: string[];
}

/**
 * ViewModel for Tool Configuration Panel.
 *
 * Manages state for configuring AI agent tools:
 * - Tool toggle with automatic dependency resolution
 * - Tool disable with automatic dependent tool disabling
 * - Custom tool sets (save/load/delete configurations)
 * - Tool categorization (group by category)
 * - Validation (prevent invalid dependency states, detect circular dependencies)
 */
export class ToolConfigurationVM {
  private config: ToolConfigurationConfig;
  private _enabledTools: Set<string> = new Set();
  private _toolSets: Map<string, ToolSet> = new Map();
  private toolsByName: Map<string, Tool> = new Map();
  private dependencyGraph: Map<string, Set<string>> = new Map(); // tool -> dependents
  private defaultEnabledTools: string[];

  /**
   * Creates a new ToolConfigurationVM instance.
   *
   * @param config - Configuration with available tools and callbacks
   * @throws Error if duplicate tool names found
   * @throws Error if circular dependencies detected during default tool enabling
   */
  constructor(config: ToolConfigurationConfig) {
    this.config = config;
    this.defaultEnabledTools = config.defaultEnabledTools ?? [];

    // Build tool index and validate no duplicates
    this.buildToolIndex();

    // Build dependency graph (reverse: tool -> tools that depend on it)
    this.buildDependencyGraph();

    // Enable default tools (with dependency resolution)
    this.applyDefaults();
  }

  /**
   * Builds tool index and validates no duplicate names.
   *
   * @throws Error if duplicate tool names found
   */
  private buildToolIndex(): void {
    for (const tool of this.config.availableTools) {
      if (this.toolsByName.has(tool.name)) {
        throw new Error(`Duplicate tool name found: ${tool.name}`);
      }
      this.toolsByName.set(tool.name, tool);
    }
  }

  /**
   * Builds reverse dependency graph (tool -> tools that depend on it).
   *
   * This allows efficient lookup of dependent tools when disabling a tool.
   */
  private buildDependencyGraph(): void {
    // Initialize empty sets for all tools
    for (const tool of this.config.availableTools) {
      this.dependencyGraph.set(tool.name, new Set());
    }

    // Build reverse edges
    for (const tool of this.config.availableTools) {
      for (const dep of tool.dependencies) {
        const dependents = this.dependencyGraph.get(dep);
        if (dependents) {
          dependents.add(tool.name);
        }
      }
    }
  }

  /**
   * Applies default enabled tools with dependency resolution.
   */
  private applyDefaults(): void {
    for (const toolName of this.defaultEnabledTools) {
      this.enableTool(toolName);
    }
  }

  /**
   * Enables a tool and all its dependencies (transitive).
   *
   * Uses topological sort to ensure dependencies are enabled in correct order.
   *
   * @param toolName - Name of tool to enable
   * @throws Error if tool not found
   * @throws Error if circular dependency detected
   * @throws Error if dependency not found
   * @throws Error if self-dependency detected
   */
  enableTool(toolName: string): void {
    const tool = this.toolsByName.get(toolName);
    if (!tool) {
      // Nonexistent tool - no-op (silently ignore for flexibility)
      return;
    }

    // Collect all tools to enable (tool + transitive dependencies)
    const toEnable = this.resolveDependencies(toolName);

    // Enable all tools
    for (const name of toEnable) {
      this._enabledTools.add(name);
    }

    // Notify callback
    this.notifyChange();
  }

  /**
   * Resolves all transitive dependencies for a tool using topological sort.
   *
   * @param toolName - Name of tool
   * @returns Set of tool names to enable (including the tool itself)
   * @throws Error if circular dependency detected
   * @throws Error if dependency not found
   * @throws Error if self-dependency detected
   */
  private resolveDependencies(toolName: string): Set<string> {
    const result = new Set<string>();
    const visiting = new Set<string>();
    const visited = new Set<string>();

    const visit = (name: string): void => {
      // Already processed
      if (visited.has(name)) {
        return;
      }

      // Circular dependency detected
      if (visiting.has(name)) {
        throw new Error(`Circular dependency detected involving tool: ${name}`);
      }

      const tool = this.toolsByName.get(name);
      if (!tool) {
        throw new Error(`Dependency not found: ${name}`);
      }

      // Check for self-dependency
      if (tool.dependencies.includes(name)) {
        throw new Error(`Self-dependency detected for tool: ${name}`);
      }

      visiting.add(name);

      // Visit dependencies first (depth-first)
      for (const dep of tool.dependencies) {
        visit(dep);
      }

      visiting.delete(name);
      visited.add(name);
      result.add(name);
    };

    visit(toolName);
    return result;
  }

  /**
   * Disables a tool and all tools that depend on it (cascade).
   *
   * @param toolName - Name of tool to disable
   */
  disableTool(toolName: string): void {
    const tool = this.toolsByName.get(toolName);
    if (!tool) {
      // Nonexistent tool - no-op
      return;
    }

    // If tool is not enabled, nothing to do
    if (!this._enabledTools.has(toolName)) {
      return;
    }

    // Collect all tools to disable (tool + transitive dependents)
    const toDisable = this.collectDependents(toolName);

    // Disable all tools
    for (const name of toDisable) {
      this._enabledTools.delete(name);
    }

    // Notify callback
    this.notifyChange();
  }

  /**
   * Collects all transitive dependents of a tool (tools that depend on it).
   *
   * @param toolName - Name of tool
   * @returns Set of tool names to disable (including the tool itself)
   */
  private collectDependents(toolName: string): Set<string> {
    const result = new Set<string>();
    const visited = new Set<string>();

    const visit = (name: string): void => {
      if (visited.has(name)) {
        return;
      }

      visited.add(name);
      result.add(name);

      // Visit all tools that depend on this one
      const dependents = this.dependencyGraph.get(name);
      if (dependents) {
        for (const dependent of dependents) {
          // Only visit if the dependent is currently enabled
          if (this._enabledTools.has(dependent)) {
            visit(dependent);
          }
        }
      }
    };

    visit(toolName);
    return result;
  }

  /**
   * Checks if a tool is currently enabled.
   *
   * @param toolName - Name of tool
   * @returns True if enabled, false otherwise
   */
  isToolEnabled(toolName: string): boolean {
    return this._enabledTools.has(toolName);
  }

  /**
   * Gets array of currently enabled tool names.
   *
   * Returns a copy to prevent external mutation.
   */
  get enabledTools(): string[] {
    return Array.from(this._enabledTools);
  }

  /**
   * Gets count of enabled tools.
   */
  get enabledToolCount(): number {
    return this._enabledTools.size;
  }

  /**
   * Gets total count of available tools.
   */
  get totalToolCount(): number {
    return this.config.availableTools.length;
  }

  /**
   * Clears all enabled tools.
   */
  clearEnabledTools(): void {
    this._enabledTools.clear();
    this.notifyChange();
  }

  /**
   * Resets to default enabled tools.
   */
  resetToDefaults(): void {
    this._enabledTools.clear();
    this.applyDefaults();
  }

  /**
   * Saves current enabled tools as a named tool set.
   *
   * @param name - Name of tool set
   */
  saveToolSet(name: string): void {
    const toolSet: ToolSet = {
      name,
      enabledTools: this.enabledTools,
    };
    this._toolSets.set(name, toolSet);
  }

  /**
   * Loads a saved tool set.
   *
   * No-op if tool set not found.
   *
   * @param name - Name of tool set
   */
  loadToolSet(name: string): void {
    const toolSet = this._toolSets.get(name);
    if (!toolSet) {
      // Nonexistent set - no-op
      return;
    }

    // Clear current state
    this._enabledTools.clear();

    // Enable all tools from saved set
    for (const toolName of toolSet.enabledTools) {
      this._enabledTools.add(toolName);
    }

    // Notify callback
    this.notifyChange();
  }

  /**
   * Deletes a saved tool set.
   *
   * @param name - Name of tool set
   */
  deleteToolSet(name: string): void {
    this._toolSets.delete(name);
  }

  /**
   * Lists all saved tool set names.
   */
  listToolSets(): string[] {
    return Array.from(this._toolSets.keys());
  }

  /**
   * Gets tools grouped by category.
   *
   * @param category - Category to filter by
   * @returns Array of tools in the category
   */
  getToolsByCategory(category: ToolCategory): Tool[] {
    return this.config.availableTools.filter(tool => tool.category === category);
  }

  /**
   * Lists all unique categories.
   */
  listCategories(): ToolCategory[] {
    const categories = new Set<ToolCategory>();
    for (const tool of this.config.availableTools) {
      categories.add(tool.category);
    }
    return Array.from(categories);
  }

  /**
   * Gets tool information by name.
   *
   * @param toolName - Name of tool
   * @returns Tool information, or undefined if not found
   */
  getTool(toolName: string): Tool | undefined {
    return this.toolsByName.get(toolName);
  }

  /**
   * Gets all tools that depend on the given tool.
   *
   * @param toolName - Name of tool
   * @returns Array of dependent tools
   */
  getDependentTools(toolName: string): Tool[] {
    const dependentNames = this.dependencyGraph.get(toolName);
    if (!dependentNames) {
      return [];
    }

    const dependents: Tool[] = [];
    for (const name of dependentNames) {
      const tool = this.toolsByName.get(name);
      if (tool) {
        dependents.push(tool);
      }
    }
    return dependents;
  }

  /**
   * Gets all dependencies of the given tool.
   *
   * @param toolName - Name of tool
   * @returns Array of dependency tools
   */
  getDependencies(toolName: string): Tool[] {
    const tool = this.toolsByName.get(toolName);
    if (!tool) {
      return [];
    }

    const dependencies: Tool[] = [];
    for (const depName of tool.dependencies) {
      const depTool = this.toolsByName.get(depName);
      if (depTool) {
        dependencies.push(depTool);
      }
    }
    return dependencies;
  }

  /**
   * Notifies callback of enabled tools change.
   */
  private notifyChange(): void {
    this.config.onEnabledToolsChange(this.enabledTools);
  }
}
