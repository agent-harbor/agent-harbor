/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the onboarding Advanced settings button, modal dialog, and
 * tree-organized third-party session import control (specs/User-Onboarding.md).
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { AdvancedSettingsButton, AdvancedSettingsDialog } from '../AdvancedSettingsDialog';
import {
  THIRD_PARTY_SESSION_IMPORT_AGENTS,
  createOnboardingAdvancedSettingsVM,
  defaultSessionImportSelection,
  toOnboardCompletePayload,
} from '../session-import-settings';

afterEach(cleanup);

describe('createOnboardingAdvancedSettingsVM', () => {
  it('defaults to "Import all" with all canonical third-party agents selected', () => {
    const vm = createOnboardingAdvancedSettingsVM();
    const expectedIds = THIRD_PARTY_SESSION_IMPORT_AGENTS.map(a => a.id);

    expect(vm.isOpen()).toBe(false);
    expect(vm.expanded()).toBe(false);
    expect(vm.parentCheckState()).toBe('all');
    expect(vm.isCustomized()).toBe(false);
    expect(vm.selectedCount()).toBe(expectedIds.length);
    expect(vm.selection()).toEqual({
      enabled: true,
      agents: expectedIds,
    });
    expect(defaultSessionImportSelection()).toEqual({
      enabled: true,
      agents: expectedIds,
    });
  });

  it('transitions cleanly across all / some (indeterminate) / none states', () => {
    const changes: Array<{ enabled: boolean; agents: string[] }> = [];
    const vm = createOnboardingAdvancedSettingsVM({
      onSelectionChange: sel => changes.push(sel),
    });

    // Uncheck one agent -> indeterminate ("some")
    vm.toggleAgent('cursor');
    expect(vm.parentCheckState()).toBe('some');
    expect(vm.isCustomized()).toBe(true);
    expect(vm.isAgentSelected('cursor')).toBe(false);
    expect(vm.isAgentSelected('claude-code')).toBe(true);
    expect(vm.selection().enabled).toBe(true);
    expect(vm.selection().agents).not.toContain('cursor');

    // Toggle parent from indeterminate -> selects all again
    vm.toggleAll();
    expect(vm.parentCheckState()).toBe('all');
    expect(vm.isCustomized()).toBe(false);
    expect(vm.isAgentSelected('cursor')).toBe(true);

    // Toggle parent from all -> unselects all ("none")
    vm.toggleAll();
    expect(vm.parentCheckState()).toBe('none');
    expect(vm.isCustomized()).toBe(true);
    expect(vm.selection()).toEqual({ enabled: false, agents: [] });

    // Check a single child from none -> indeterminate ("some") with 1 agent
    vm.toggleAgent('claude-code');
    expect(vm.parentCheckState()).toBe('some');
    expect(vm.selection()).toEqual({ enabled: true, agents: ['claude-code'] });

    // Reset restores "Import all"
    vm.resetToDefault();
    expect(vm.parentCheckState()).toBe('all');
    expect(vm.selectedCount()).toBe(THIRD_PARTY_SESSION_IMPORT_AGENTS.length);
    expect(changes).toHaveLength(5);
  });

  it('formats POST /api/onboard/complete payload cleanly', () => {
    const payload = toOnboardCompletePayload({
      enabled: true,
      agents: ['codex', 'claude-code'],
    });
    // Preserves canonical ordering
    expect(payload).toEqual({
      session_import: {
        enabled: true,
        agents: ['claude-code', 'codex'],
      },
    });
    expect(toOnboardCompletePayload({ enabled: false, agents: ['codex'] })).toEqual({
      session_import: {
        enabled: false,
        agents: [],
      },
    });
  });

  it('hydrates supported_agents dynamically from GET /api/onboard/status shape', () => {
    const vm = createOnboardingAdvancedSettingsVM();
    vm.applySelection({
      enabled: true,
      agents: ['claude-code'],
      supported_agents: [
        { id: 'claude-code', display_name: 'Claude Code' },
        { id: 'codex', display_name: 'Codex' },
        { id: 'custom-agent', display_name: 'Custom Agent' },
      ],
    });

    expect(vm.agents()).toEqual([
      { id: 'claude-code', label: 'Claude Code' },
      { id: 'codex', label: 'Codex' },
      { id: 'custom-agent', label: 'Custom Agent' },
    ]);
    expect(vm.totalCount()).toBe(3);
    expect(vm.parentCheckState()).toBe('some');
    expect(vm.selection()).toEqual({ enabled: true, agents: ['claude-code'] });

    vm.toggleAll();
    expect(vm.parentCheckState()).toBe('all');
    expect(toOnboardCompletePayload(vm.selection())).toEqual({
      session_import: {
        enabled: true,
        agents: ['claude-code', 'codex', 'custom-agent'],
      },
    });
  });
});

describe('AdvancedSettingsButton & AdvancedSettingsDialog', () => {
  it('opens on click, defaults to collapsed "Import all", expands/collapses children, and reflects indeterminate state', () => {
    const onSelectionChange = vi.fn();
    const vm = createOnboardingAdvancedSettingsVM({ onSelectionChange });

    render(() => (
      <>
        <AdvancedSettingsButton vm={vm} />
        <AdvancedSettingsDialog vm={vm} />
      </>
    ));

    // Dialog starts closed; non-mandatory trigger button is visible without customized dot
    expect(screen.queryByTestId('onboarding-advanced-settings-dialog')).toBeNull();
    expect(screen.queryByTestId('onboarding-advanced-settings-customized-dot')).toBeNull();

    // Open dialog
    fireEvent.click(screen.getByTestId('onboarding-advanced-settings-button'));
    const dialog = screen.getByTestId('onboarding-advanced-settings-dialog');
    expect(dialog).toBeInTheDocument();

    // No nested-interactive role="treeitem" wrapping checkboxes or buttons
    expect(dialog.querySelector('[role="treeitem"]')).toBeNull();

    // Root node defaults to checked, NOT indeterminate, collapsed, with "Import all" badge
    const toggleBtn = screen.getByTestId('session-import-tree-toggle');
    expect(toggleBtn.getAttribute('aria-expanded')).toBe('false');
    expect(toggleBtn.getAttribute('aria-controls')).toBe('session-import-tree-children');
    const parentCheckbox = screen.getByTestId('session-import-select-all') as HTMLInputElement;
    expect(parentCheckbox.checked).toBe(true);
    expect(parentCheckbox.indeterminate).toBe(false);
    expect(screen.getByTestId('session-import-summary')).toHaveTextContent('Import all');
    expect(screen.queryByTestId('session-import-tree-children')).toBeNull();

    // Expand tree via chevron
    fireEvent.click(toggleBtn);
    expect(toggleBtn.getAttribute('aria-expanded')).toBe('true');
    expect(screen.getByTestId('session-import-tree-children')).toBeInTheDocument();

    // Every supported third-party agent is rendered and checked by default
    for (const agent of THIRD_PARTY_SESSION_IMPORT_AGENTS) {
      const child = screen.getByTestId(`session-import-agent-${agent.id}`) as HTMLInputElement;
      expect(child.checked).toBe(true);
    }

    // Uncheck one agent -> parent becomes indeterminate and summary shows partial count
    fireEvent.click(screen.getByTestId('session-import-agent-cursor'));
    expect(parentCheckbox.checked).toBe(false);
    expect(parentCheckbox.indeterminate).toBe(true);
    expect(parentCheckbox.getAttribute('aria-checked')).toBe('mixed');
    expect(screen.getByTestId('session-import-summary')).toHaveTextContent(
      `${THIRD_PARTY_SESSION_IMPORT_AGENTS.length - 1} of ${THIRD_PARTY_SESSION_IMPORT_AGENTS.length}`,
    );
    expect(screen.getByTestId('session-import-reset')).toBeInTheDocument();

    // Click parent while indeterminate -> re-checks all
    fireEvent.click(parentCheckbox);
    expect(parentCheckbox.checked).toBe(true);
    expect(parentCheckbox.indeterminate).toBe(false);
    expect(screen.getByTestId('session-import-summary')).toHaveTextContent('Import all');

    // Click parent while all checked -> unchecks all ("Off")
    fireEvent.click(parentCheckbox);
    expect(parentCheckbox.checked).toBe(false);
    expect(parentCheckbox.indeterminate).toBe(false);
    expect(screen.getByTestId('session-import-summary')).toHaveTextContent('Off');
    expect(
      (screen.getByTestId('session-import-agent-claude-code') as HTMLInputElement).checked,
    ).toBe(false);

    // Close dialog via Done button; customized dot now appears on trigger button
    fireEvent.click(screen.getByTestId('advanced-settings-done'));
    expect(screen.queryByTestId('onboarding-advanced-settings-dialog')).toBeNull();
    expect(screen.getByTestId('onboarding-advanced-settings-customized-dot')).toBeInTheDocument();
    expect(onSelectionChange).toHaveBeenCalled();
  });
});
