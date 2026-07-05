/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task details live-data wiring tests.
 *
 * The production task details route renders the connected ActivityTimeline
 * component, which owns the activity SSE subscription. The route should only
 * subscribe to modified-file events for its files panel. Keeping this contract
 * explicit prevents duplicate timeline subscribers in live WebUI sessions.
 */

import { mkdirSync, writeFileSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { randomUUID } from 'node:crypto';

import { describe, expect, it } from 'vitest';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

describe('Task details live wiring', () => {
  it('uses the modified-files hook directly without a duplicate timeline facade', () => {
    const testDir = dirname(fileURLToPath(import.meta.url));
    const routePath = resolve(testDir, '../tasks/[id].tsx');
    const source = readFileSync(routePath, 'utf8');

    const logPath = writeTestLog(
      'task-details-live-wiring',
      [
        `route=${routePath}`,
        `imports_useModifiedFiles=${source.includes('import { useModifiedFiles }')}`,
        `imports_useSessionDetails=${source.includes('import { useSessionDetails }')}`,
        `imports_standalone_dag=${source.includes('buildStandaloneSessionDagFromSessionList')}`,
        `imports_starting_point_summary=${source.includes('../../../components/task-details/StartingPointSummary')}`,
        `imports_starting_point_vm=${source.includes('../../../viewmodel/task-details-starting-point-summary-vm')}`,
        `imports_starting_point_maintenance=${source.includes('../../../components/task-details/StartingPointMaintenanceStatus')}`,
        `imports_starting_point_maintenance_vm=${source.includes('../../../viewmodel/task-details-starting-point-maintenance-vm')}`,
        `imports_starting_point_image_gc=${source.includes('../../../components/task-details/StartingPointImageGcStatus')}`,
        `imports_starting_point_image_gc_vm=${source.includes('../../../viewmodel/task-details-starting-point-image-gc-vm')}`,
        `declares_taskSessionGraph=${source.includes('const taskSessionGraph = createMemo')}`,
        `declares_modifiedFilesResult=${source.includes('const modifiedFilesResult = useModifiedFiles')}`,
        `declares_startingPointSummary=${source.includes('const startingPointSummary = createMemo(() => buildTaskDetailsStartingPointSummary(task()))')}`,
        `fetches_branchMaintenance=${source.includes('apiClient.getStartingPointBranchMaintenanceStatus()')}`,
        `fetches_imageGc=${source.includes('apiClient.getStartingPointImageGcStatus()')}`,
        `branchMaintenance_quiet_errors=${source.includes('catch {\n      return null;\n    }')}`,
        `declares_startingPointMaintenanceStatus=${source.includes('const startingPointMaintenanceStatus = createMemo(() =>')}`,
        `declares_startingPointImageGcStatus=${source.includes('const startingPointImageGcStatus = createMemo(() =>')}`,
        `passes_focused_task_to_maintenance_vm=${source.includes('session: task(),')}`,
        `renders_startingPointSummary=${source.includes('<StartingPointSummary summary={startingPointSummary()} />')}`,
        `renders_startingPointMaintenanceStatus=${source.includes('<StartingPointMaintenanceStatus status={startingPointMaintenanceStatus()} />')}`,
        `renders_startingPointImageGcStatus=${source.includes('<StartingPointImageGcStatus status={startingPointImageGcStatus()} />')}`,
        `declares_sessionDetails=${source.includes('const sessionDetails = useSessionDetails')}`,
      ].join('\n'),
    );

    expect(source, `log: ${logPath}`).toContain('import { useModifiedFiles }');
    expect(source, `log: ${logPath}`).toContain('buildStandaloneSessionDagFromSessionList');
    expect(source, `log: ${logPath}`).toContain(
      '../../../components/task-details/StartingPointSummary',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../../viewmodel/task-details-starting-point-summary-vm',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../../components/task-details/StartingPointMaintenanceStatus',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../../viewmodel/task-details-starting-point-maintenance-vm',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../../components/task-details/StartingPointImageGcStatus',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../../viewmodel/task-details-starting-point-image-gc-vm',
    );
    expect(source, `log: ${logPath}`).toContain('const taskSessionGraph = createMemo');
    expect(source, `log: ${logPath}`).toContain('apiClient.listSessions({ perPage: 200 })');
    expect(source, `log: ${logPath}`).toContain('const modifiedFilesResult = useModifiedFiles');
    expect(source, `log: ${logPath}`).toContain(
      'const startingPointSummary = createMemo(() => buildTaskDetailsStartingPointSummary(task()))',
    );
    expect(source, `log: ${logPath}`).toContain(
      'apiClient.getStartingPointBranchMaintenanceStatus()',
    );
    expect(source, `log: ${logPath}`).toContain('apiClient.getStartingPointImageGcStatus()');
    expect(source, `log: ${logPath}`).toContain('catch {\n      return null;\n    }');
    expect(source, `log: ${logPath}`).toContain(
      'const startingPointMaintenanceStatus = createMemo(() =>',
    );
    expect(source, `log: ${logPath}`).toContain(
      'const startingPointImageGcStatus = createMemo(() =>',
    );
    expect(source, `log: ${logPath}`).toContain('session: task(),');
    expect(source, `log: ${logPath}`).toContain(
      '<StartingPointSummary summary={startingPointSummary()} />',
    );
    expect(source, `log: ${logPath}`).toContain(
      '<StartingPointMaintenanceStatus status={startingPointMaintenanceStatus()} />',
    );
    expect(source, `log: ${logPath}`).toContain(
      '<StartingPointImageGcStatus status={startingPointImageGcStatus()} />',
    );
    expect(source, `log: ${logPath}`).not.toContain('import { useSessionDetails }');
    expect(source, `log: ${logPath}`).not.toContain('const sessionDetails = useSessionDetails');
  });

  it('preserves REST file inspection errors instead of rendering them as an empty file list', () => {
    const testDir = dirname(fileURLToPath(import.meta.url));
    const routePath = resolve(testDir, '../tasks/[id].tsx');
    const source = readFileSync(routePath, 'utf8');

    const logPath = writeTestLog(
      'task-details-file-inspection-errors',
      [
        `route=${routePath}`,
        `declares_sessionFilesError=${source.includes('const [sessionFilesError')}`,
        `declares_diffError=${source.includes('const [diffError')}`,
        `uses_describeApiError=${source.includes('describeApiError(error')}`,
        `uses_fileInspectionEmptyState=${source.includes('fileInspectionEmptyState(fileInspectionError(), fileInspectionLoading())')}`,
        `declares_fileInspectionLoading=${source.includes('const fileInspectionLoading = createMemo')}`,
        `passes_fileInspectionLoading=${source.includes('fileInspectionEmptyState(fileInspectionError(), fileInspectionLoading())')}`,
        `passes_emptyMessage=${source.includes('emptyMessage={modifiedFilesEmptyState().message}')}`,
        `passes_emptyTone=${source.includes('emptyTone={modifiedFilesEmptyState().tone}')}`,
      ].join('\n'),
    );

    expect(source, `log: ${logPath}`).toContain('const [sessionFilesError');
    expect(source, `log: ${logPath}`).toContain('const [diffError');
    expect(source, `log: ${logPath}`).toContain('describeApiError(error');
    expect(source, `log: ${logPath}`).toContain('const fileInspectionLoading = createMemo');
    expect(source, `log: ${logPath}`).toContain(
      'fileInspectionEmptyState(fileInspectionError(), fileInspectionLoading())',
    );
    expect(source, `log: ${logPath}`).toContain('emptyMessage={modifiedFilesEmptyState().message}');
    expect(source, `log: ${logPath}`).toContain('emptyTone={modifiedFilesEmptyState().tone}');
  });

  it('constrains the live session selector so long VM ids cannot overlap breadcrumbs', () => {
    const testDir = dirname(fileURLToPath(import.meta.url));
    const routePath = resolve(testDir, '../tasks/[id].tsx');
    const source = readFileSync(routePath, 'utf8');

    const logPath = writeTestLog(
      'task-details-session-selector-width',
      [
        `route=${routePath}`,
        `has_selector=${source.includes('data-testid="task-details-session-selector"')}`,
        `uses_fixed_width=${source.includes('w-56 max-w-full flex-none truncate')}`,
        `uses_growing_selector=${source.includes('flex-[1_1_14rem]')}`,
      ].join('\n'),
    );

    expect(source, `log: ${logPath}`).toContain('data-testid="task-details-session-selector"');
    expect(source, `log: ${logPath}`).toContain('w-56 max-w-full flex-none truncate');
    expect(source, `log: ${logPath}`).not.toContain('flex-[1_1_14rem]');
  });
});
