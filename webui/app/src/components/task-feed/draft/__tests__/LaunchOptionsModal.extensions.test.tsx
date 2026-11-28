/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX13/EX17 — per-task Extras toggle in the launch dialog.
 *
 * Exercises the `LaunchOptionsModal` per-task Extras section: only
 * `affects_sessions = true` Extras are offered as toggles (a `[[ui_plugins]]`-only
 * Extra is never listed), and toggling one (with a per-task option override)
 * folds it into the structured `extras.with` / `extras.without` carried on the
 * task-create request. The projection is the same `ExtensionsRequest` shape the REST
 * `CreateTaskRequest.extras` field consumes.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';
import {
  LaunchOptionsModal,
  type LaunchExtensionOption,
  type LaunchOptions,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';

const OFFERED: LaunchExtensionOption[] = [
  // Disabled by default, session-affecting, with a schema-driven option.
  {
    name: 'figma-wireframing',
    title: 'Figma Wireframing',
    affectsSessions: true,
    enabledByDefault: false,
    optionsSchema: [{ key: 'window', type: 'string', label: 'Window' }],
  },
  // Enabled by default, session-affecting (no options).
  {
    name: 'spec-review',
    title: 'Spec Review',
    affectsSessions: true,
    enabledByDefault: true,
  },
  // A `[[ui_plugins]]`-only workspace surface — must NOT be offered per-task.
  {
    name: 'dashboard-panel',
    title: 'Dashboard Panel',
    affectsSessions: false,
    enabledByDefault: false,
  },
];

describe('verify_launch_dialog_per_task_extras_toggle', () => {
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('does not offer a [[ui_plugins]]-only Extra as a per-task session toggle', () => {
    render(() => (
      <LaunchOptionsModal isOpen={true} onClose={() => {}} onApply={() => {}} extras={OFFERED} />
    ));

    expect(screen.getByTestId('extra-toggle-figma-wireframing')).toBeTruthy();
    expect(screen.getByTestId('extra-toggle-spec-review')).toBeTruthy();
    // The UI-only Extra is filtered out of the per-task toggle list.
    expect(screen.queryByTestId('extra-toggle-dashboard-panel')).toBeNull();
  });

  it('folds a toggled-on Extra + per-task option into the task-create extras.with', () => {
    let applied: LaunchOptions | null = null;
    render(() => (
      <LaunchOptionsModal
        isOpen={true}
        onClose={() => {}}
        onApply={o => (applied = o)}
        extras={OFFERED}
      />
    ));

    // Enable the disabled-by-default Extra, then set its per-task option.
    fireEvent.click(screen.getByTestId('extra-toggle-figma-wireframing'));
    fireEvent.input(screen.getByTestId('extra-option-figma-wireframing-window'), {
      target: { value: '30d' },
    });

    fireEvent.click(screen.getByTestId('launch-options-apply'));

    expect(applied).not.toBeNull();
    const extras = applied!.extras;
    expect(extras.with).toEqual([{ name: 'figma-wireframing', options: { window: '30d' } }]);
    // spec-review stays at its enabled default → no with/without entry.
    expect(extras.without).toEqual([]);
  });

  it('records a default-enabled Extra turned off in task-create extras.without', () => {
    let applied: LaunchOptions | null = null;
    render(() => (
      <LaunchOptionsModal
        isOpen={true}
        onClose={() => {}}
        onApply={o => (applied = o)}
        extras={OFFERED}
      />
    ));

    // Turn OFF the default-enabled Extra.
    fireEvent.click(screen.getByTestId('extra-toggle-spec-review'));
    fireEvent.click(screen.getByTestId('launch-options-apply'));

    expect(applied).not.toBeNull();
    expect(applied!.extras.without).toEqual(['spec-review']);
    expect(applied!.extras.with).toEqual([]);
  });
});
