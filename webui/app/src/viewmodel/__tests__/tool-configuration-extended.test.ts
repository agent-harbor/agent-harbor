/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M18: Tool Configuration Extended Features Tests
 *
 * Comprehensive test suite for extended tool configuration functionality:
 * - Tool presets (PRD line 324)
 * - Category information (PRD line 322)
 * - Dependency indicators (PRD line 323)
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
    defaultEnabledTools: [],
    ...overrides,
  };
}

describe('M18: Tool Configuration Extended Features Tests', () => {
  // =========================================================================
  // Tool Presets (PRD Line 324)
  // =========================================================================

  describe('Tool Presets', () => {
    it('test_presets_initial_empty: verifies no presets exist initially', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Assert
      expect(vm.presets).toEqual([]);
    });

    it('test_preset_create: verifies creating a preset from current enabled tools', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      vm.enableTool('write');
      vm.enableTool('bash');

      // Act
      const preset = vm.createPreset('Basic Development', 'Basic tools for development');

      // Assert
      expect(preset.name).toBe('Basic Development');
      expect(preset.description).toBe('Basic tools for development');
      expect(preset.enabledTools).toEqual(expect.arrayContaining(['read', 'write', 'bash']));
      expect(preset.builtIn).toBe(false);
      expect(preset.id).toMatch(/^preset_/);
      expect(preset.createdAt).toBeDefined();
      expect(preset.modifiedAt).toBeDefined();
    });

    it('test_preset_create_with_icon: verifies creating preset with optional icon', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');

      // Act
      const preset = vm.createPreset('Test Preset', 'Description', 'document-icon');

      // Assert
      expect(preset.icon).toBe('document-icon');
    });

    it('test_preset_primary_categories: verifies preset records primary categories', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      vm.enableTool('write');
      vm.enableTool('bash');
      vm.enableTool('grep');

      // Act
      const preset = vm.createPreset('Mixed Preset', 'Mixed tools');

      // Assert: file has 2 tools, execution has 1, search has 1
      expect(preset.primaryCategories).toContain('file');
      expect(preset.primaryCategories[0]).toBe('file'); // Most tools = first
    });

    it('test_preset_get_by_id: verifies getting preset by ID', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      const preset = vm.createPreset('Test', 'Desc');

      // Act
      const retrieved = vm.getPreset(preset.id);

      // Assert
      expect(retrieved).toBeDefined();
      expect(retrieved?.name).toBe('Test');
    });

    it('test_preset_get_nonexistent: verifies undefined for nonexistent preset', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      const retrieved = vm.getPreset('nonexistent-id');

      // Assert
      expect(retrieved).toBeUndefined();
    });

    it('test_preset_apply: verifies applying a preset loads its tools', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      vm.enableTool('write');
      const preset = vm.createPreset('Saved State', 'Desc');

      // Change state
      vm.clearEnabledTools();
      vm.enableTool('bash');
      expect(vm.isToolEnabled('read')).toBe(false);

      // Act
      const applied = vm.applyPreset(preset.id);

      // Assert
      expect(applied).toBe(true);
      expect(vm.isToolEnabled('read')).toBe(true);
      expect(vm.isToolEnabled('write')).toBe(true);
      expect(vm.isToolEnabled('bash')).toBe(false);
    });

    it('test_preset_apply_nonexistent: verifies applying nonexistent preset fails', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      const applied = vm.applyPreset('nonexistent');

      // Assert
      expect(applied).toBe(false);
    });

    it('test_preset_update_metadata: verifies updating preset name/description', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      const preset = vm.createPreset('Original', 'Original desc');

      // Act
      const updated = vm.updatePreset(preset.id, {
        name: 'Updated Name',
        description: 'Updated description',
      });

      // Assert
      expect(updated?.name).toBe('Updated Name');
      expect(updated?.description).toBe('Updated description');
      expect(new Date(updated!.modifiedAt).getTime()).toBeGreaterThan(
        new Date(preset.createdAt).getTime() - 1000,
      );
    });

    it('test_preset_update_tools: verifies updating preset with current tools', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      const preset = vm.createPreset('Test', 'Desc');
      expect(preset.enabledTools).toEqual(['read']);

      // Change state
      vm.enableTool('write');
      vm.enableTool('bash');

      // Act
      const updated = vm.updatePresetTools(preset.id);

      // Assert
      expect(updated?.enabledTools).toEqual(expect.arrayContaining(['read', 'write', 'bash']));
    });

    it('test_preset_delete: verifies deleting a preset', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      const preset = vm.createPreset('To Delete', 'Desc');
      expect(vm.presets).toHaveLength(1);

      // Act
      const deleted = vm.deletePreset(preset.id);

      // Assert
      expect(deleted).toBe(true);
      expect(vm.presets).toHaveLength(0);
    });

    it('test_preset_delete_nonexistent: verifies deleting nonexistent returns false', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      const deleted = vm.deletePreset('nonexistent');

      // Assert
      expect(deleted).toBe(false);
    });

    it('test_builtin_preset_cannot_be_deleted: verifies built-in presets cannot be deleted', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      const now = new Date().toISOString();
      vm.addBuiltInPreset({
        id: 'builtin-1',
        name: 'Built-in Preset',
        description: 'A built-in preset',
        enabledTools: ['read', 'write'],
        primaryCategories: ['file'],
        icon: undefined,
        createdAt: now,
        modifiedAt: now,
      });

      // Act
      const deleted = vm.deletePreset('builtin-1');

      // Assert
      expect(deleted).toBe(false);
      expect(vm.presets).toHaveLength(1);
    });

    it('test_builtin_preset_cannot_be_updated: verifies built-in presets cannot be updated', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      const now = new Date().toISOString();
      vm.addBuiltInPreset({
        id: 'builtin-1',
        name: 'Built-in Preset',
        description: 'A built-in preset',
        enabledTools: ['read', 'write'],
        primaryCategories: ['file'],
        icon: undefined,
        createdAt: now,
        modifiedAt: now,
      });

      // Act
      const updated = vm.updatePreset('builtin-1', { name: 'New Name' });
      const updatedTools = vm.updatePresetTools('builtin-1');

      // Assert
      expect(updated).toBeUndefined();
      expect(updatedTools).toBeUndefined();
      expect(vm.getPreset('builtin-1')?.name).toBe('Built-in Preset');
    });

    it('test_presets_sorted_by_name: verifies presets are sorted alphabetically', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      vm.createPreset('Zebra', 'Z preset');
      vm.createPreset('Alpha', 'A preset');
      vm.createPreset('Mike', 'M preset');

      // Act
      const presets = vm.presets;

      // Assert
      expect(presets.map(p => p.name)).toEqual(['Alpha', 'Mike', 'Zebra']);
    });
  });

  // =========================================================================
  // Category Information (PRD Line 322)
  // =========================================================================

  describe('Category Information', () => {
    it('test_get_category_info: verifies getting info for all categories', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      const info = vm.getCategoryInfo();

      // Assert
      expect(info.length).toBeGreaterThan(0);
      info.forEach(cat => {
        expect(cat.category).toBeDefined();
        expect(cat.displayName).toBeDefined();
        expect(cat.description).toBeDefined();
        expect(cat.icon).toBeDefined();
        expect(cat.toolCount).toBeGreaterThanOrEqual(0);
        expect(cat.enabledCount).toBeGreaterThanOrEqual(0);
      });
    });

    it('test_category_info_tool_count: verifies tool count per category', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      const info = vm.getCategoryInfo();

      // Assert
      const fileInfo = info.find(c => c.category === 'file');
      expect(fileInfo?.toolCount).toBe(4); // read, write, edit, delete

      const searchInfo = info.find(c => c.category === 'search');
      expect(searchInfo?.toolCount).toBe(3); // grep, glob, semantic_search

      const executionInfo = info.find(c => c.category === 'execution');
      expect(executionInfo?.toolCount).toBe(3); // bash, python, test_runner

      const networkInfo = info.find(c => c.category === 'network');
      expect(networkInfo?.toolCount).toBe(3); // http_get, http_post, api_client
    });

    it('test_category_info_enabled_count: verifies enabled count updates', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      vm.enableTool('write');
      vm.enableTool('bash');

      // Act
      const info = vm.getCategoryInfo();

      // Assert
      const fileInfo = info.find(c => c.category === 'file');
      expect(fileInfo?.enabledCount).toBe(2); // read, write

      const executionInfo = info.find(c => c.category === 'execution');
      expect(executionInfo?.enabledCount).toBe(1); // bash
    });

    it('test_category_info_display_names: verifies display names are human-readable', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      const info = vm.getCategoryInfo();

      // Assert
      const fileInfo = info.find(c => c.category === 'file');
      expect(fileInfo?.displayName).toBe('File Operations');

      const searchInfo = info.find(c => c.category === 'search');
      expect(searchInfo?.displayName).toBe('Search');
    });

    it('test_get_category_info_for: verifies getting info for specific category', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read');
      vm.enableTool('write');

      // Act
      const info = vm.getCategoryInfoFor('file');

      // Assert
      expect(info?.category).toBe('file');
      expect(info?.toolCount).toBe(4);
      expect(info?.enabledCount).toBe(2);
    });

    it('test_enable_category: verifies enabling all tools in a category', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      vm.enableCategory('file');

      // Assert: All file tools enabled (including dependencies)
      expect(vm.isToolEnabled('read')).toBe(true);
      expect(vm.isToolEnabled('write')).toBe(true);
      expect(vm.isToolEnabled('edit')).toBe(true);
      expect(vm.isToolEnabled('delete')).toBe(true);
    });

    it('test_disable_category: verifies disabling all tools in a category', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableCategory('file');

      // Act
      vm.disableCategory('file');

      // Assert
      expect(vm.isToolEnabled('read')).toBe(false);
      expect(vm.isToolEnabled('write')).toBe(false);
      expect(vm.isToolEnabled('edit')).toBe(false);
      expect(vm.isToolEnabled('delete')).toBe(false);
    });
  });

  // =========================================================================
  // Dependency Indicators (PRD Line 323)
  // =========================================================================

  describe('Dependency Indicators', () => {
    it('test_dependency_indicator_basic: verifies dependency indicator structure', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      const indicator = vm.getDependencyIndicator('edit');

      // Assert
      expect(indicator?.toolName).toBe('edit');
      expect(indicator?.dependencies).toEqual(['read']);
      expect(indicator?.dependents).toEqual([]);
      expect(indicator?.dependenciesSatisfied).toBe(false);
      expect(indicator?.isRequiredByEnabled).toBe(false);
    });

    it('test_dependency_indicator_satisfied: verifies dependencies satisfied check', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read'); // Satisfy 'edit's dependency

      // Act
      const indicator = vm.getDependencyIndicator('edit');

      // Assert
      expect(indicator?.dependenciesSatisfied).toBe(true);
    });

    it('test_dependency_indicator_required_by_enabled: verifies required-by check', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('edit'); // This enables 'read' as dependency

      // Act
      const indicator = vm.getDependencyIndicator('read');

      // Assert
      expect(indicator?.isRequiredByEnabled).toBe(true);
      expect(indicator?.dependents).toContain('edit');
    });

    it('test_dependency_indicator_nonexistent: verifies undefined for nonexistent tool', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      const indicator = vm.getDependencyIndicator('nonexistent');

      // Assert
      expect(indicator).toBeUndefined();
    });

    it('test_get_all_dependency_indicators: verifies getting all indicators', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act
      const indicators = vm.getAllDependencyIndicators();

      // Assert
      expect(indicators.size).toBe(config.availableTools.length);
      expect(indicators.has('read')).toBe(true);
      expect(indicators.has('edit')).toBe(true);
    });

    it('test_toggle_impact_on_enable: verifies tools affected when enabling', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: Check impact of enabling 'edit' (depends on 'read')
      const impact = vm.getToggleImpact('edit');

      // Assert
      expect(impact.onEnable).toContain('read');
    });

    it('test_toggle_impact_on_disable: verifies tools affected when disabling', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('edit'); // This enables 'read'
      vm.enableTool('delete'); // This also depends on 'read'

      // Act: Check impact of disabling 'read'
      const impact = vm.getToggleImpact('read');

      // Assert
      expect(impact.onDisable).toContain('edit');
      expect(impact.onDisable).toContain('delete');
    });

    it('test_toggle_impact_no_dependencies: verifies empty impact for independent tool', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);

      // Act: 'read' has no dependencies
      const impact = vm.getToggleImpact('read');

      // Assert
      expect(impact.onEnable).toEqual([]);
    });

    it('test_toggle_impact_already_enabled: verifies no impact for already enabled deps', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new ToolConfigurationVM(config);
      vm.enableTool('read'); // Pre-enable the dependency

      // Act: Check impact of enabling 'edit' when 'read' already enabled
      const impact = vm.getToggleImpact('edit');

      // Assert: 'read' is already enabled, so it's not in onEnable
      expect(impact.onEnable).not.toContain('read');
    });
  });
});
