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

import { format, t } from '../l10n';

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
 * Tool preset with metadata for saved configurations (PRD line 324).
 * Presets are like tool sets but with additional metadata and can be
 * marked as built-in (shipped with the application) or user-created.
 */
export interface ToolPreset {
  /** Unique preset identifier */
  id: string;
  /** Human-readable preset name */
  name: string;
  /** Description of what this preset is for */
  description: string;
  /** List of enabled tool names in this preset */
  enabledTools: string[];
  /** Whether this is a built-in preset (cannot be deleted) */
  builtIn: boolean;
  /** Icon identifier for UI display, or undefined if not set */
  icon: string | undefined;
  /** Categories that are primarily used in this preset */
  primaryCategories: ToolCategory[];
  /** Creation timestamp (ISO string) */
  createdAt: string;
  /** Last modified timestamp (ISO string) */
  modifiedAt: string;
}

/**
 * Tool category metadata for UI display.
 */
export interface CategoryInfo {
  /** Category identifier */
  category: ToolCategory;
  /** Display name for the category */
  displayName: string;
  /** Description of the category */
  description: string;
  /** Icon identifier for UI display */
  icon: string;
  /** Number of tools in this category */
  toolCount: number;
  /** Number of enabled tools in this category */
  enabledCount: number;
}

/**
 * Dependency indicator information for a tool.
 */
export interface DependencyIndicator {
  /** Tool name */
  toolName: string;
  /** Direct dependencies (tools this tool requires) */
  dependencies: string[];
  /** Direct dependents (tools that require this tool) */
  dependents: string[];
  /** Whether all dependencies are satisfied (enabled) */
  dependenciesSatisfied: boolean;
  /** Whether this tool is required by any enabled tool */
  isRequiredByEnabled: boolean;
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

  // Preset management (PRD line 324)
  private _presets: Map<string, ToolPreset> = new Map();

  // Category display metadata. The names and descriptions are functions, so
  // they are formatted in the current locale when read, not at module load.
  private static categoryDisplayName(category: ToolCategory): string {
    switch (category) {
      case 'file':
        return format(t({ ctx: 'tool category' })`File Operations`);
      case 'search':
        return format(t({ ctx: 'tool category' })`Search`);
      case 'execution':
        return format(t({ ctx: 'tool category' })`Execution`);
      case 'network':
        return format(t({ ctx: 'tool category' })`Network`);
      case 'other':
        return format(t({ ctx: 'tool category' })`Other`);
    }
  }

  private static categoryDescription(category: ToolCategory): string {
    switch (category) {
      case 'file':
        return format(t`Read, write, edit, and delete files in the workspace`);
      case 'search':
        return format(t`Search for patterns and find files`);
      case 'execution':
        return format(t`Execute commands and run scripts`);
      case 'network':
        return format(t`Make HTTP requests and interact with APIs`);
      case 'other':
        return format(t`Other utility tools`);
    }
  }

  private static readonly CATEGORY_ICONS: Record<ToolCategory, string> = {
    file: 'document',
    search: 'magnifying-glass',
    execution: 'terminal',
    network: 'globe',
    other: 'puzzle',
  };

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

  // =========================================================================
  // Tool Presets (PRD Line 324)
  // =========================================================================

  /**
   * Gets all available presets.
   *
   * @returns Array of presets sorted by name
   */
  get presets(): ToolPreset[] {
    return Array.from(this._presets.values()).sort((a, b) => a.name.localeCompare(b.name));
  }

  /**
   * Gets a preset by ID.
   *
   * @param id - Preset ID
   * @returns Preset, or undefined if not found
   */
  getPreset(id: string): ToolPreset | undefined {
    return this._presets.get(id);
  }

  /**
   * Creates a new preset from current enabled tools.
   *
   * @param name - Preset name
   * @param description - Preset description
   * @param icon - Optional icon identifier
   * @returns The created preset
   */
  createPreset(name: string, description: string, icon?: string): ToolPreset {
    const id = `preset_${Date.now()}_${Math.random().toString(36).slice(2, 9)}`;
    const now = new Date().toISOString();

    // Determine primary categories from enabled tools
    const categoryCount = new Map<ToolCategory, number>();
    for (const toolName of this._enabledTools) {
      const tool = this.toolsByName.get(toolName);
      if (tool) {
        categoryCount.set(tool.category, (categoryCount.get(tool.category) ?? 0) + 1);
      }
    }

    // Get categories with at least one enabled tool
    const primaryCategories = Array.from(categoryCount.entries())
      .filter(([, count]) => count > 0)
      .sort((a, b) => b[1] - a[1])
      .map(([category]) => category);

    const preset: ToolPreset = {
      id,
      name,
      description,
      enabledTools: this.enabledTools,
      builtIn: false,
      icon,
      primaryCategories,
      createdAt: now,
      modifiedAt: now,
    };

    this._presets.set(id, preset);
    return preset;
  }

  /**
   * Adds a built-in preset (cannot be deleted by users).
   *
   * @param preset - Preset to add
   */
  addBuiltInPreset(preset: Omit<ToolPreset, 'builtIn'>): void {
    const fullPreset: ToolPreset = {
      ...preset,
      builtIn: true,
    };
    this._presets.set(preset.id, fullPreset);
  }

  /**
   * Updates an existing preset.
   * Cannot update built-in presets.
   *
   * @param id - Preset ID
   * @param updates - Partial preset updates
   * @returns Updated preset, or undefined if not found or built-in
   */
  updatePreset(
    id: string,
    updates: Partial<Pick<ToolPreset, 'name' | 'description' | 'icon'>>,
  ): ToolPreset | undefined {
    const preset = this._presets.get(id);
    if (!preset || preset.builtIn) {
      return undefined;
    }

    const updated: ToolPreset = {
      ...preset,
      ...updates,
      modifiedAt: new Date().toISOString(),
    };

    this._presets.set(id, updated);
    return updated;
  }

  /**
   * Updates preset with current enabled tools.
   * Cannot update built-in presets.
   *
   * @param id - Preset ID
   * @returns Updated preset, or undefined if not found or built-in
   */
  updatePresetTools(id: string): ToolPreset | undefined {
    const preset = this._presets.get(id);
    if (!preset || preset.builtIn) {
      return undefined;
    }

    // Recalculate primary categories
    const categoryCount = new Map<ToolCategory, number>();
    for (const toolName of this._enabledTools) {
      const tool = this.toolsByName.get(toolName);
      if (tool) {
        categoryCount.set(tool.category, (categoryCount.get(tool.category) ?? 0) + 1);
      }
    }

    const primaryCategories = Array.from(categoryCount.entries())
      .filter(([, count]) => count > 0)
      .sort((a, b) => b[1] - a[1])
      .map(([category]) => category);

    const updated: ToolPreset = {
      ...preset,
      enabledTools: this.enabledTools,
      primaryCategories,
      modifiedAt: new Date().toISOString(),
    };

    this._presets.set(id, updated);
    return updated;
  }

  /**
   * Deletes a preset.
   * Cannot delete built-in presets.
   *
   * @param id - Preset ID
   * @returns True if deleted, false if not found or built-in
   */
  deletePreset(id: string): boolean {
    const preset = this._presets.get(id);
    if (!preset || preset.builtIn) {
      return false;
    }
    return this._presets.delete(id);
  }

  /**
   * Applies a preset (loads its enabled tools).
   *
   * @param id - Preset ID
   * @returns True if applied, false if not found
   */
  applyPreset(id: string): boolean {
    const preset = this._presets.get(id);
    if (!preset) {
      return false;
    }

    this._enabledTools.clear();
    for (const toolName of preset.enabledTools) {
      this._enabledTools.add(toolName);
    }
    this.notifyChange();
    return true;
  }

  // =========================================================================
  // Category Information (PRD Line 322)
  // =========================================================================

  /**
   * Gets detailed information about all categories.
   *
   * @returns Array of category information objects
   */
  getCategoryInfo(): CategoryInfo[] {
    const categories = this.listCategories();
    return categories.map(category => {
      const tools = this.getToolsByCategory(category);
      const enabledCount = tools.filter(tool => this._enabledTools.has(tool.name)).length;

      return {
        category,
        displayName: ToolConfigurationVM.categoryDisplayName(category),
        description: ToolConfigurationVM.categoryDescription(category),
        icon: ToolConfigurationVM.CATEGORY_ICONS[category],
        toolCount: tools.length,
        enabledCount,
      };
    });
  }

  /**
   * Gets category information for a specific category.
   *
   * @param category - Category to get info for
   * @returns Category information, or undefined if category has no tools
   */
  getCategoryInfoFor(category: ToolCategory): CategoryInfo | undefined {
    const tools = this.getToolsByCategory(category);
    if (tools.length === 0) {
      return undefined;
    }

    const enabledCount = tools.filter(tool => this._enabledTools.has(tool.name)).length;

    return {
      category,
      displayName: ToolConfigurationVM.categoryDisplayName(category),
      description: ToolConfigurationVM.categoryDescription(category),
      icon: ToolConfigurationVM.CATEGORY_ICONS[category],
      toolCount: tools.length,
      enabledCount,
    };
  }

  /**
   * Enables all tools in a category.
   *
   * @param category - Category to enable
   */
  enableCategory(category: ToolCategory): void {
    const tools = this.getToolsByCategory(category);
    for (const tool of tools) {
      this.enableTool(tool.name);
    }
  }

  /**
   * Disables all tools in a category.
   *
   * @param category - Category to disable
   */
  disableCategory(category: ToolCategory): void {
    const tools = this.getToolsByCategory(category);
    for (const tool of tools) {
      this.disableTool(tool.name);
    }
  }

  // =========================================================================
  // Dependency Indicators (PRD Line 323)
  // =========================================================================

  /**
   * Gets dependency indicator information for a tool.
   *
   * @param toolName - Name of tool
   * @returns Dependency indicator, or undefined if tool not found
   */
  getDependencyIndicator(toolName: string): DependencyIndicator | undefined {
    const tool = this.toolsByName.get(toolName);
    if (!tool) {
      return undefined;
    }

    const dependents = Array.from(this.dependencyGraph.get(toolName) ?? []);

    // Check if all dependencies are satisfied
    const dependenciesSatisfied = tool.dependencies.every(dep => this._enabledTools.has(dep));

    // Check if any enabled tool depends on this one
    const isRequiredByEnabled = dependents.some(dep => this._enabledTools.has(dep));

    return {
      toolName,
      dependencies: tool.dependencies,
      dependents,
      dependenciesSatisfied,
      isRequiredByEnabled,
    };
  }

  /**
   * Gets dependency indicators for all tools.
   *
   * @returns Map of tool names to their dependency indicators
   */
  getAllDependencyIndicators(): Map<string, DependencyIndicator> {
    const indicators = new Map<string, DependencyIndicator>();
    for (const toolName of this.toolsByName.keys()) {
      const indicator = this.getDependencyIndicator(toolName);
      if (indicator) {
        indicators.set(toolName, indicator);
      }
    }
    return indicators;
  }

  /**
   * Gets tools that would be affected if a tool is toggled.
   * For enable: returns dependencies that would be auto-enabled.
   * For disable: returns dependents that would be auto-disabled.
   *
   * @param toolName - Name of tool to toggle
   * @returns Object with affected tools for enable and disable scenarios
   */
  getToggleImpact(toolName: string): { onEnable: string[]; onDisable: string[] } {
    const tool = this.toolsByName.get(toolName);
    if (!tool) {
      return { onEnable: [], onDisable: [] };
    }

    // For enable: collect all dependencies not already enabled
    let onEnable: string[] = [];
    try {
      const toEnable = this.resolveDependencies(toolName);
      onEnable = Array.from(toEnable).filter(
        name => name !== toolName && !this._enabledTools.has(name),
      );
    } catch {
      // Circular dependency or other error - return empty
    }

    // For disable: collect all enabled dependents
    const toDisable = this.collectDependents(toolName);
    const onDisable = Array.from(toDisable).filter(name => name !== toolName);

    return { onEnable, onDisable };
  }
}
