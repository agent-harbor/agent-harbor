/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M18: Tool Configuration Panel ViewModel Tests
 *
 * Comprehensive test suite for tool configuration functionality covering:
 * - Tool toggle with dependencies (enabling A auto-enables B, C)
 * - Tool disable with dependents (disabling A auto-disables D, E)
 * - Custom tool sets (save/load/delete configurations)
 * - Tool categorization (group by category)
 * - Validation (prevent invalid dependency states)
 * - Edge cases (circular dependencies, nonexistent tools)
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect } from 'vitest';
import {
  ToolConfigurationVM,
  type ToolConfigurationConfig,
  type Tool,
  type ToolCategory,
} from '@agent-harbor/webui-shared/viewmodel/tool-configuration-vm';

/**
 * Helper to create a test tool fixture
 */
function createTool(
  name: string,
  category: ToolCategory,
  dependencies: string[] = [],
  description?: string,
): Tool {
  return {
    name,
    category,
    dependencies,
    description: description ?? `${name} tool`,
  };
}

/**
 * Helper to create a test configuration fixture
 */
function createTestConfig(overrides?: Partial<ToolConfigurationConfig>): ToolConfigurationConfig {
  return {
    availableTools: [
      // File operations
      createTool('read', 'file', [], 'Read files from the workspace'),
      createTool('write', 'file', [], 'Write files to the workspace'),
      createTool('edit', 'file', ['read'], 'Edit existing files'),
      createTool('delete', 'file', ['read'], 'Delete files'),

      // Search operations
      createTool('grep', 'search', [], 'Search for patterns in files'),
      createTool('glob', 'search', [], 'Find files by pattern'),
      createTool('semantic_search', 'search', ['grep'], 'AI-powered semantic search'),

      // Execution operations
      createTool('bash', 'execution', [], 'Execute shell commands'),
      createTool('python', 'execution', ['bash'], 'Run Python scripts'),
      createTool('test_runner', 'execution', ['bash'], 'Run test suites'),

      // Network operations
      createTool('http_get', 'network', [], 'Make HTTP GET requests'),
      createTool('http_post', 'network', [], 'Make HTTP POST requests'),
      createTool('api_client', 'network', ['http_get', 'http_post'], 'Interact with APIs'),
    ],
    onEnabledToolsChange: () => {},
    defaultEnabledTools: ['read', 'write', 'bash', 'grep', 'glob'],
    ...overrides,
  };
}

describe('M18: Tool Configuration Panel ViewModel Tests', () => {
  describe('Tool Toggle with Dependencies', () => {
    it('test_tool_toggle_dependencies: verifies enabling tool enables its dependencies', () => {
      // Arrange: Create VM with tools that have dependencies
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Enable 'edit' which depends on 'read'
      vm.enableTool('edit');

      // Assert: Both 'edit' and its dependency 'read' should be enabled
      expect(vm.isToolEnabled('edit')).toBe(true);
      expect(vm.isToolEnabled('read')).toBe(true);
    });

    it('test_tool_toggle_transitive_dependencies: verifies transitive dependency resolution', () => {
      // Arrange: Create tools with transitive dependencies
      const config = createTestConfig({
        availableTools: [
          createTool('A', 'file', []),
          createTool('B', 'file', ['A']),
          createTool('C', 'file', ['B']),
          createTool('D', 'file', ['C']),
        ],
      });
      const vm = new ToolConfigurationVM(config);

      // Act: Enable 'D' which transitively depends on A, B, C
      vm.enableTool('D');

      // Assert: All transitive dependencies should be enabled
      expect(vm.isToolEnabled('D')).toBe(true);
      expect(vm.isToolEnabled('C')).toBe(true);
      expect(vm.isToolEnabled('B')).toBe(true);
      expect(vm.isToolEnabled('A')).toBe(true);
    });

    it('test_tool_toggle_multiple_dependencies: verifies tool with multiple dependencies', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Enable 'api_client' which depends on both 'http_get' and 'http_post'
      vm.enableTool('api_client');

      // Assert: All dependencies should be enabled
      expect(vm.isToolEnabled('api_client')).toBe(true);
      expect(vm.isToolEnabled('http_get')).toBe(true);
      expect(vm.isToolEnabled('http_post')).toBe(true);
    });

    it('test_tool_toggle_already_enabled_dependency: verifies enabling tool with already-enabled dependency', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Enable 'read' first, then enable 'edit' which depends on 'read'
      vm.enableTool('read');
      const enabledCountBefore = vm.enabledTools.length;

      vm.enableTool('edit');

      // Assert: 'read' should not be duplicated, only 'edit' should be added
      expect(vm.enabledTools.length).toBe(enabledCountBefore + 1);
      expect(vm.isToolEnabled('edit')).toBe(true);
      expect(vm.isToolEnabled('read')).toBe(true);
    });

    it('test_tool_toggle_enable_nonexistent_tool: verifies enabling nonexistent tool is no-op', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Try to enable nonexistent tool
      vm.enableTool('nonexistent_tool');

      // Assert: Should not affect state
      expect(vm.isToolEnabled('nonexistent_tool')).toBe(false);
    });
  });

  describe('Tool Disable with Dependents', () => {
    it('test_tool_validation: verifies disabling dependency disables dependent tools', () => {
      // Arrange: Enable tools with dependencies
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('edit'); // This enables 'read' as dependency

      // Act: Disable 'read' which is a dependency of 'edit'
      vm.disableTool('read');

      // Assert: Both 'read' and 'edit' should be disabled
      expect(vm.isToolEnabled('read')).toBe(false);
      expect(vm.isToolEnabled('edit')).toBe(false);
    });

    it('test_tool_disable_cascade: verifies cascading disable of dependent tools', () => {
      // Arrange: Create chain of dependencies A → B → C → D
      const config = createTestConfig({
        availableTools: [
          createTool('A', 'file', []),
          createTool('B', 'file', ['A']),
          createTool('C', 'file', ['B']),
          createTool('D', 'file', ['C']),
        ],
      });
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('D'); // Enables all: A, B, C, D

      // Act: Disable 'A' (root dependency)
      vm.disableTool('A');

      // Assert: All dependent tools should be disabled
      expect(vm.isToolEnabled('A')).toBe(false);
      expect(vm.isToolEnabled('B')).toBe(false);
      expect(vm.isToolEnabled('C')).toBe(false);
      expect(vm.isToolEnabled('D')).toBe(false);
    });

    it('test_tool_disable_multiple_dependents: verifies disabling tool with multiple dependents', () => {
      // Arrange: Create tool with multiple dependents
      // 'read' ← 'edit', 'delete'
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('edit'); // Enables 'read' and 'edit'
      vm.enableTool('delete'); // Enables 'delete' (read already enabled)

      // Act: Disable 'read'
      vm.disableTool('read');

      // Assert: All dependents should be disabled
      expect(vm.isToolEnabled('read')).toBe(false);
      expect(vm.isToolEnabled('edit')).toBe(false);
      expect(vm.isToolEnabled('delete')).toBe(false);
    });

    it('test_tool_disable_shared_dependency: verifies disabling shared dependency', () => {
      // Arrange: api_client depends on both http_get and http_post
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('api_client'); // Enables http_get, http_post, api_client

      // Act: Disable one dependency (http_get)
      vm.disableTool('http_get');

      // Assert: api_client should be disabled (missing dependency)
      expect(vm.isToolEnabled('http_get')).toBe(false);
      expect(vm.isToolEnabled('api_client')).toBe(false);
      // http_post can remain enabled (no dependent tools requiring it)
      expect(vm.isToolEnabled('http_post')).toBe(true);
    });

    it('test_tool_disable_nonexistent_tool: verifies disabling nonexistent tool is no-op', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Try to disable nonexistent tool
      vm.disableTool('nonexistent_tool');

      // Assert: Should not affect state
      expect(vm.isToolEnabled('nonexistent_tool')).toBe(false);
    });

    it('test_tool_disable_already_disabled: verifies disabling already-disabled tool is no-op', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Disable tool that's already disabled
      vm.disableTool('edit');

      // Assert: Should remain disabled
      expect(vm.isToolEnabled('edit')).toBe(false);
    });
  });

  describe('Custom Tool Sets', () => {
    it('test_tool_custom_sets: verifies save/load tool configurations', () => {
      // Arrange: Create config with NO default enabled tools
      const config = createTestConfig({ defaultEnabledTools: [] });
      const vm = new ToolConfigurationVM(config);

      // Act: Enable specific tools and save as custom set
      vm.enableTool('read');
      vm.enableTool('write');
      vm.enableTool('bash');
      vm.saveToolSet('basic_set');

      // Modify current state
      vm.enableTool('grep');
      vm.enableTool('glob');
      expect(vm.enabledTools.length).toBeGreaterThan(3);

      // Load saved set
      vm.loadToolSet('basic_set');

      // Assert: Should restore to saved state
      expect(vm.enabledTools).toHaveLength(3);
      expect(vm.isToolEnabled('read')).toBe(true);
      expect(vm.isToolEnabled('write')).toBe(true);
      expect(vm.isToolEnabled('bash')).toBe(true);
      expect(vm.isToolEnabled('grep')).toBe(false);
      expect(vm.isToolEnabled('glob')).toBe(false);
    });

    it('test_tool_custom_sets_multiple: verifies saving multiple tool sets', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Create multiple tool sets
      vm.enableTool('read');
      vm.enableTool('write');
      vm.saveToolSet('file_ops');

      vm.clearEnabledTools();
      vm.enableTool('bash');
      vm.enableTool('python');
      vm.saveToolSet('execution');

      vm.clearEnabledTools();
      vm.enableTool('grep');
      vm.enableTool('glob');
      vm.saveToolSet('search');

      // Assert: Should have 3 saved sets
      expect(vm.listToolSets()).toHaveLength(3);
      expect(vm.listToolSets()).toEqual(
        expect.arrayContaining(['file_ops', 'execution', 'search']),
      );

      // Verify loading each set
      vm.loadToolSet('file_ops');
      expect(vm.enabledTools).toEqual(expect.arrayContaining(['read', 'write']));

      vm.loadToolSet('execution');
      expect(vm.enabledTools).toEqual(expect.arrayContaining(['bash', 'python']));

      vm.loadToolSet('search');
      expect(vm.enabledTools).toEqual(expect.arrayContaining(['grep', 'glob']));
    });

    it('test_tool_custom_sets_overwrite: verifies overwriting existing tool set', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Save initial set
      vm.enableTool('read');
      vm.saveToolSet('my_set');

      // Modify and save again with same name
      vm.clearEnabledTools();
      vm.enableTool('write');
      vm.saveToolSet('my_set');

      // Load set
      vm.clearEnabledTools();
      vm.loadToolSet('my_set');

      // Assert: Should have latest configuration
      expect(vm.enabledTools).toEqual(['write']);
      expect(vm.isToolEnabled('read')).toBe(false);
      expect(vm.isToolEnabled('write')).toBe(true);
    });

    it('test_tool_custom_sets_delete: verifies deleting tool set', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Save and delete set
      vm.enableTool('read');
      vm.saveToolSet('temp_set');
      expect(vm.listToolSets()).toContain('temp_set');

      vm.deleteToolSet('temp_set');

      // Assert: Set should be deleted
      expect(vm.listToolSets()).not.toContain('temp_set');
    });

    it('test_tool_custom_sets_load_nonexistent: verifies loading nonexistent set is no-op', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      const enabledBefore = [...vm.enabledTools];

      // Act: Try to load nonexistent set
      vm.loadToolSet('nonexistent_set');

      // Assert: State should not change
      expect(vm.enabledTools).toEqual(enabledBefore);
    });

    it('test_tool_custom_sets_with_dependencies: verifies saving sets preserves dependencies', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Enable tool with dependencies and save
      vm.enableTool('edit'); // Enables 'read' as dependency
      vm.saveToolSet('with_deps');

      // Clear and reload
      vm.clearEnabledTools();
      vm.loadToolSet('with_deps');

      // Assert: Both tool and dependency should be restored
      expect(vm.isToolEnabled('edit')).toBe(true);
      expect(vm.isToolEnabled('read')).toBe(true);
    });
  });

  describe('Tool Categorization', () => {
    it('test_tool_categorization: verifies grouping tools by category', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Get tools by category
      const fileTools = vm.getToolsByCategory('file');
      const searchTools = vm.getToolsByCategory('search');
      const executionTools = vm.getToolsByCategory('execution');
      const networkTools = vm.getToolsByCategory('network');

      // Assert: Each category should contain correct tools
      expect(fileTools.map(t => t.name)).toEqual(
        expect.arrayContaining(['read', 'write', 'edit', 'delete']),
      );
      expect(searchTools.map(t => t.name)).toEqual(
        expect.arrayContaining(['grep', 'glob', 'semantic_search']),
      );
      expect(executionTools.map(t => t.name)).toEqual(
        expect.arrayContaining(['bash', 'python', 'test_runner']),
      );
      expect(networkTools.map(t => t.name)).toEqual(
        expect.arrayContaining(['http_get', 'http_post', 'api_client']),
      );
    });

    it('test_tool_categorization_list_categories: verifies listing all categories', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Get all categories
      const categories = vm.listCategories();

      // Assert: Should contain all categories
      expect(categories).toEqual(
        expect.arrayContaining(['file', 'search', 'execution', 'network']),
      );
      expect(categories).toHaveLength(4);
    });

    it('test_tool_categorization_empty_category: verifies empty category returns empty array', () => {
      // Arrange
      const config = createTestConfig({
        availableTools: [createTool('read', 'file', [])],
      });
      const vm = new ToolConfigurationVM(config);

      // Act: Get tools from category with no tools
      const tools = vm.getToolsByCategory('network');

      // Assert: Should return empty array
      expect(tools).toEqual([]);
    });
  });

  describe('Validation and Edge Cases', () => {
    it('test_tool_validation_circular_dependency: verifies circular dependency detection', () => {
      // Arrange: Create tools with circular dependency (A → B → A)
      const config = createTestConfig({
        availableTools: [createTool('A', 'file', ['B']), createTool('B', 'file', ['A'])],
      });

      // Act & Assert: Should detect circular dependency during construction or enabling
      // Implementation should throw error or handle gracefully
      expect(() => {
        const vm = new ToolConfigurationVM(config);
        vm.enableTool('A');
      }).toThrow(/circular dependency/i);
    });

    it('test_tool_validation_missing_dependency: verifies handling missing dependency', () => {
      // Arrange: Create tool with nonexistent dependency
      const config = createTestConfig({
        availableTools: [createTool('tool_with_missing_dep', 'file', ['nonexistent'])],
      });

      // Act & Assert: Should handle gracefully
      expect(() => {
        const vm = new ToolConfigurationVM(config);
        vm.enableTool('tool_with_missing_dep');
      }).toThrow(/dependency.*not found/i);
    });

    it('test_tool_validation_self_dependency: verifies self-dependency is invalid', () => {
      // Arrange: Create tool that depends on itself
      const config = createTestConfig({
        availableTools: [createTool('self_dep', 'file', ['self_dep'])],
      });

      // Act & Assert: Should detect self-dependency
      expect(() => {
        const vm = new ToolConfigurationVM(config);
        vm.enableTool('self_dep');
      }).toThrow(/self.*dependency/i);
    });

    it('test_tool_validation_duplicate_tool_names: verifies duplicate tool names are rejected', () => {
      // Arrange: Create config with duplicate tool names
      const config = createTestConfig({
        availableTools: [
          createTool('duplicate', 'file', []),
          createTool('duplicate', 'search', []),
        ],
      });

      // Act & Assert: Should reject duplicate names during construction
      expect(() => {
        new ToolConfigurationVM(config);
      }).toThrow(/duplicate.*tool/i);
    });

    it('test_tool_default_enabled_tools: verifies default enabled tools are applied', () => {
      // Arrange: Create config with default enabled tools
      const config = createTestConfig({
        defaultEnabledTools: ['read', 'write', 'bash'],
      });

      // Act: Create VM
      const vm = new ToolConfigurationVM(config);

      // Assert: Default tools should be enabled
      expect(vm.isToolEnabled('read')).toBe(true);
      expect(vm.isToolEnabled('write')).toBe(true);
      expect(vm.isToolEnabled('bash')).toBe(true);
      expect(vm.isToolEnabled('grep')).toBe(false);
    });

    it('test_tool_default_enabled_with_dependencies: verifies default enabled tools enable dependencies', () => {
      // Arrange: Create config with default enabled tool that has dependencies
      const config = createTestConfig({
        defaultEnabledTools: ['edit'], // 'edit' depends on 'read'
      });

      // Act: Create VM
      const vm = new ToolConfigurationVM(config);

      // Assert: Both tool and dependency should be enabled
      expect(vm.isToolEnabled('edit')).toBe(true);
      expect(vm.isToolEnabled('read')).toBe(true);
    });

    it('test_tool_callback_invocation: verifies callback is invoked on tool enable/disable', () => {
      // Arrange
      let callbackInvoked = false;
      let enabledTools: string[] = [];
      const config = createTestConfig({
        onEnabledToolsChange: (tools: string[]) => {
          callbackInvoked = true;
          enabledTools = tools;
        },
      });
      const vm = new ToolConfigurationVM(config);

      // Act: Enable tool
      vm.enableTool('read');

      // Assert: Callback should be invoked
      expect(callbackInvoked).toBe(true);
      expect(enabledTools).toContain('read');
    });
  });

  describe('Tool Information', () => {
    it('test_tool_get_info: verifies getting tool information', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Get tool info
      const toolInfo = vm.getTool('edit');

      // Assert: Should return tool details
      expect(toolInfo).toBeDefined();
      expect(toolInfo?.name).toBe('edit');
      expect(toolInfo?.category).toBe('file');
      expect(toolInfo?.dependencies).toEqual(['read']);
      expect(toolInfo?.description).toBe('Edit existing files');
    });

    it('test_tool_get_dependents: verifies getting tools that depend on a given tool', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Get tools that depend on 'read'
      const dependents = vm.getDependentTools('read');

      // Assert: Should return 'edit' and 'delete'
      expect(dependents.map(t => t.name)).toEqual(expect.arrayContaining(['edit', 'delete']));
      expect(dependents).toHaveLength(2);
    });

    it('test_tool_get_dependencies: verifies getting dependencies of a tool', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Get dependencies of 'api_client'
      const dependencies = vm.getDependencies('api_client');

      // Assert: Should return 'http_get' and 'http_post'
      expect(dependencies.map(t => t.name)).toEqual(
        expect.arrayContaining(['http_get', 'http_post']),
      );
      expect(dependencies).toHaveLength(2);
    });

    it('test_tool_count_enabled: verifies counting enabled tools', () => {
      // Arrange: Create config with NO default enabled tools
      const config = createTestConfig({ defaultEnabledTools: [] });
      const vm = new ToolConfigurationVM(config);

      // Act: Enable some tools
      vm.enableTool('read');
      vm.enableTool('write');
      vm.enableTool('bash');

      // Assert: Should count enabled tools
      expect(vm.enabledToolCount).toBe(3);
    });

    it('test_tool_count_total: verifies getting total tool count', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Get total count
      const totalCount = vm.totalToolCount;

      // Assert: Should match available tools count
      expect(totalCount).toBe(config.availableTools.length);
    });
  });

  describe('State Management', () => {
    it('test_tool_clear_enabled: verifies clearing all enabled tools', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      vm.enableTool('write');
      vm.enableTool('bash');
      expect(vm.enabledTools.length).toBeGreaterThan(0);

      // Act: Clear all
      vm.clearEnabledTools();

      // Assert: No tools should be enabled
      expect(vm.enabledTools).toHaveLength(0);
      expect(vm.enabledToolCount).toBe(0);
    });

    it('test_tool_reset_to_defaults: verifies resetting to default configuration', () => {
      // Arrange
      const config = createTestConfig({
        defaultEnabledTools: ['read', 'write'],
      });
      const vm = new ToolConfigurationVM(config);

      // Act: Modify state then reset
      vm.enableTool('bash');
      vm.enableTool('grep');
      expect(vm.enabledTools.length).toBeGreaterThan(2);

      vm.resetToDefaults();

      // Assert: Should return to default state
      expect(vm.enabledTools).toEqual(expect.arrayContaining(['read', 'write']));
      expect(vm.enabledTools).toHaveLength(2);
    });

    it('test_tool_state_immutability: verifies enabled tools array is not mutated externally', () => {
      // Arrange: Create config with NO default enabled tools
      const config = createTestConfig({ defaultEnabledTools: [] });
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');

      // Act: Get enabled tools and try to mutate
      const enabledTools = vm.enabledTools;
      enabledTools.push('write'); // Try to mutate

      // Assert: Internal state should not be affected
      expect(vm.enabledTools).toEqual(['read']);
      expect(vm.isToolEnabled('write')).toBe(false);
    });
  });
});
