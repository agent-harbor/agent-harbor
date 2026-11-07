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

/**
 * The page's source is the route plus its View and ViewModel (WTA-AREQ8): the
 * source checks below look for text anywhere in the page, wherever it lives.
 */
function readTaskDetailsPageSource(routePath: string): string {
  const pages = resolve(dirname(routePath), '../../../pages/task-details');
  return [
    routePath,
    resolve(pages, 'TaskDetailsPageView.tsx'),
    resolve(pages, 'task-details-page-vm.ts'),
  ]
    .map(path => readFileSync(path, 'utf8'))
    .join('\n');
}

describe('Task details live wiring', () => {
  it('uses the modified-files hook directly without a duplicate timeline facade', () => {
    const testDir = dirname(fileURLToPath(import.meta.url));
    const routePath = resolve(testDir, '../tasks/[id].tsx');
    const source = readTaskDetailsPageSource(routePath);

    const logPath = writeTestLog(
      'task-details-live-wiring',
      [
        `route=${routePath}`,
        `imports_useModifiedFiles=${source.includes('import { useModifiedFiles }')}`,
        `imports_useSessionDetails=${source.includes('import { useSessionDetails }')}`,
        `imports_standalone_dag=${source.includes('buildStandaloneSessionDagFromSessionList')}`,
        `imports_starting_point_summary=${source.includes('../../components/task-details/StartingPointSummary')}`,
        `imports_starting_point_vm=${source.includes('../../viewmodel/task-details-starting-point-summary-vm')}`,
        `imports_starting_point_maintenance=${source.includes('../../components/task-details/StartingPointMaintenanceStatus')}`,
        `imports_starting_point_maintenance_vm=${source.includes('../../viewmodel/task-details-starting-point-maintenance-vm')}`,
        `imports_starting_point_image_gc=${source.includes('../../components/task-details/StartingPointImageGcStatus')}`,
        `imports_starting_point_image_gc_vm=${source.includes('../../viewmodel/task-details-starting-point-image-gc-vm')}`,
        `declares_taskSessionGraph=${source.includes('const taskSessionGraph = createMemo')}`,
        `declares_modifiedFilesResult=${source.includes('const modifiedFilesResult = useModifiedFiles')}`,
        `declares_startingPointSummary=${source.includes('const startingPointSummary = createMemo(() => buildTaskDetailsStartingPointSummary(task()))')}`,
        `fetches_branchMaintenance=${source.includes('services.api.getStartingPointBranchMaintenanceStatus()')}`,
        `fetches_imageGc=${source.includes('services.api.getStartingPointImageGcStatus()')}`,
        `branchMaintenance_quiet_errors=${source.includes('catch {\n      return null;\n    }')}`,
        `declares_startingPointMaintenanceStatus=${source.includes('const startingPointMaintenanceStatus = createMemo(() =>')}`,
        `declares_startingPointImageGcStatus=${source.includes('const startingPointImageGcStatus = createMemo(() =>')}`,
        `passes_focused_task_to_maintenance_vm=${source.includes('session: task(),')}`,
        `renders_startingPointSummary=${source.includes('<StartingPointSummary summary={startingPointSummary()}')}`,
        `renders_startingPointMaintenanceStatus=${source.includes('<StartingPointMaintenanceStatus')}`,
        `renders_startingPointImageGcStatus=${source.includes('<StartingPointImageGcStatus')}`,
        `declares_live_gate=${source.includes('const liveFocusedSessionId = createMemo')}`,
        `gates_modified_files=${source.includes('useModifiedFiles(liveFocusedSessionId')}`,
        `passes_authoritative_status=${source.includes('sessionStatus={focusedSessionStatus()!}')}`,
        `declares_sessionDetails=${source.includes('const sessionDetails = useSessionDetails')}`,
      ].join('\n'),
    );

    expect(source, `log: ${logPath}`).toContain('import { useModifiedFiles }');
    expect(source, `log: ${logPath}`).toContain('buildStandaloneSessionDagFromSessionList');
    expect(source, `log: ${logPath}`).toContain(
      '../../components/task-details/StartingPointSummary',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../viewmodel/task-details-starting-point-summary-vm',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../components/task-details/StartingPointMaintenanceStatus',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../viewmodel/task-details-starting-point-maintenance-vm',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../components/task-details/StartingPointImageGcStatus',
    );
    expect(source, `log: ${logPath}`).toContain(
      '../../viewmodel/task-details-starting-point-image-gc-vm',
    );
    expect(source, `log: ${logPath}`).toContain('const taskSessionGraph = createMemo');
    expect(source, `log: ${logPath}`).toContain('services.api.listSessions({ perPage: 200 })');
    expect(source, `log: ${logPath}`).toContain('const modifiedFilesResult = useModifiedFiles');
    expect(source, `log: ${logPath}`).toContain(
      'const startingPointSummary = createMemo(() => buildTaskDetailsStartingPointSummary(task()))',
    );
    expect(source, `log: ${logPath}`).toContain(
      'services.api.getStartingPointBranchMaintenanceStatus()',
    );
    expect(source, `log: ${logPath}`).toContain('services.api.getStartingPointImageGcStatus()');
    expect(source, `log: ${logPath}`).toContain('catch {\n      return null;\n    }');
    expect(source, `log: ${logPath}`).toContain(
      'const startingPointMaintenanceStatus = createMemo(() =>',
    );
    expect(source, `log: ${logPath}`).toContain(
      'const startingPointImageGcStatus = createMemo(() =>',
    );
    expect(source, `log: ${logPath}`).toContain('session: task(),');
    expect(source, `log: ${logPath}`).toContain(
      '<StartingPointSummary summary={startingPointSummary()}',
    );
    expect(source, `log: ${logPath}`).toContain('<StartingPointMaintenanceStatus');
    expect(source, `log: ${logPath}`).toContain('<StartingPointImageGcStatus');
    expect(source, `log: ${logPath}`).toContain('const liveFocusedSessionId = createMemo');
    expect(source, `log: ${logPath}`).toContain('useModifiedFiles(liveFocusedSessionId');
    expect(source, `log: ${logPath}`).toContain(
      'useTokenUsage(liveFocusedSessionId, { subscribe: services.events })',
    );
    expect(source, `log: ${logPath}`).toContain(
      'useContextFiles(liveFocusedSessionId, { subscribe: services.events })',
    );
    expect(source, `log: ${logPath}`).toContain('focusedSessionStatus() !== undefined');
    expect(source, `log: ${logPath}`).toContain('sessionStatus={focusedSessionStatus()!}');
    expect(source, `log: ${logPath}`).not.toContain('import { useSessionDetails }');
    expect(source, `log: ${logPath}`).not.toContain('const sessionDetails = useSessionDetails');
  });

  it('preserves REST file inspection errors instead of rendering them as an empty file list', () => {
    const testDir = dirname(fileURLToPath(import.meta.url));
    const routePath = resolve(testDir, '../tasks/[id].tsx');
    const source = readTaskDetailsPageSource(routePath);

    const logPath = writeTestLog(
      'task-details-file-inspection-errors',
      [
        `route=${routePath}`,
        `declares_sessionFilesError=${source.includes('const sessionFilesError = () => sessionFilesData.error')}`,
        `declares_diffError=${source.includes('const [diffError')}`,
        `uses_describeApiError=${source.includes('describeApiError(error')}`,
        `uses_fileInspectionEmptyState=${source.includes('fileInspectionEmptyState(fileInspectionError(), fileInspectionLoading())')}`,
        `declares_fileInspectionLoading=${source.includes('const fileInspectionLoading = createMemo')}`,
        `passes_fileInspectionLoading=${source.includes('fileInspectionEmptyState(fileInspectionError(), fileInspectionLoading())')}`,
        `passes_emptyMessage=${source.includes('emptyMessage={modifiedFilesEmptyState().message}')}`,
        `passes_emptyTone=${source.includes('emptyTone={modifiedFilesEmptyState().tone}')}`,
      ].join('\n'),
    );

    expect(source, `log: ${logPath}`).toContain(
      'const sessionFilesError = () => sessionFilesData.error',
    );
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
    const source = readTaskDetailsPageSource(routePath);

    const logPath = writeTestLog(
      'task-details-session-selector-width',
      [
        `route=${routePath}`,
        `has_selector=${source.includes('data-testid="task-details-session-selector"')}`,
        `uses_mobile_flex=${source.includes('min-w-0 flex-1 truncate rounded border border-bdr')}`,
        `uses_desktop_fixed_width=${source.includes('sm:w-56 sm:flex-none')}`,
        `uses_growing_selector=${source.includes('flex-[1_1_14rem]')}`,
      ].join('\n'),
    );

    expect(source, `log: ${logPath}`).toContain('data-testid="task-details-session-selector"');
    expect(source, `log: ${logPath}`).toContain(
      'min-w-0 flex-1 truncate rounded border border-bdr',
    );
    expect(source, `log: ${logPath}`).toContain('sm:w-56 sm:flex-none');
    expect(source, `log: ${logPath}`).not.toContain('flex-[1_1_14rem]');
  });

  it('mounts the activity feed only after a focused session is resolved', () => {
    const testDir = dirname(fileURLToPath(import.meta.url));
    const routePath = resolve(testDir, '../tasks/[id].tsx');
    const source = readTaskDetailsPageSource(routePath);

    const logPath = writeTestLog(
      'task-details-activity-feed-focused-session-guard',
      [
        `route=${routePath}`,
        `guards_activity_feed=${source.includes('<Show when={clientMounted() && focusedSessionId()}>')}`,
        `passes_resolved_session=${source.includes('sessionId={focusedSessionId()!}')}`,
        `passes_live_initial_events=${source.includes('initialEvents={initialActivityEvents}')}`,
        `passes_empty_session=${source.includes("sessionId={focusedSessionId() ?? ''}")}`,
      ].join('\n'),
    );

    expect(source, `log: ${logPath}`).toContain('clientMounted() &&');
    expect(source, `log: ${logPath}`).toContain('focusedSessionId() !== undefined');
    expect(source, `log: ${logPath}`).toContain('focusedSessionStatus() !== undefined');
    expect(source, `log: ${logPath}`).toContain('sessionId={focusedSessionId()!}');
    expect(source, `log: ${logPath}`).toContain('initialEvents={initialActivityEvents}');
    expect(source, `log: ${logPath}`).not.toContain("sessionId={focusedSessionId() ?? ''}");
  });

  it('prioritizes live activity over secondary controls on phone-sized task details', () => {
    const testDir = dirname(fileURLToPath(import.meta.url));
    const routePath = resolve(testDir, '../tasks/[id].tsx');
    const source = readTaskDetailsPageSource(routePath);

    const logPath = writeTestLog(
      'task-details-mobile-activity-priority',
      [
        `route=${routePath}`,
        `strip_secondary=${source.includes('class="hidden px-0 sm:block"')}`,
        `composer_secondary=${source.includes("'hidden sm:block': centerView() !== 'terminal'")}`,
        `activity_still_flex=${source.includes('class="min-h-0 flex-1"')}`,
      ].join('\n'),
    );

    expect(source, `log: ${logPath}`).toContain('class="hidden px-0 sm:block"');
    expect(source, `log: ${logPath}`).toContain("'hidden sm:block': centerView() !== 'terminal'");
    expect(source, `log: ${logPath}`).toContain('class="min-h-0 flex-1"');
  });

  it('keeps production and Storybook on the same page View and its shared shell', () => {
    const testDir = dirname(fileURLToPath(import.meta.url));
    const routePath = resolve(testDir, '../tasks/[id].tsx');
    // Storybook renders the production page View (WTA-AREQ5), not a layout of its own.
    const storiesPath = resolve(testDir, '../../../stories/pages/TaskDetails.stories.tsx');
    const appShellPath = resolve(testDir, '../../../components/task-details/TaskDetailsShell.tsx');
    // The shell is rendered by the page View (WTA-AREQ8), not by the route module.
    const route = readFileSync(
      resolve(dirname(routePath), '../../../pages/task-details/TaskDetailsPageView.tsx'),
      'utf8',
    );
    const stories = readFileSync(storiesPath, 'utf8');
    const appShell = readFileSync(appShellPath, 'utf8');
    const logPath = writeTestLog(
      'task-details-shared-production-storybook-shell',
      [
        `route=${routePath}`,
        `stories=${storiesPath}`,
        `app_shell=${appShellPath}`,
        `route_uses_shell=${route.includes('<TaskDetailsShell')}`,
        `storybook_uses_page_view=${stories.includes('<TaskDetailsPageView')}`,
        `app_shell_reexports_shared=${appShell.includes('@agent-harbor/webui-shared/components/task-details/TaskDetailsShell')}`,
      ].join('\n'),
    );

    expect(route, `log: ${logPath}`).toContain('<TaskDetailsShell');
    expect(stories, `log: ${logPath}`).toContain('<TaskDetailsPageView');
    expect(appShell, `log: ${logPath}`).toContain(
      '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell',
    );
  });
});
