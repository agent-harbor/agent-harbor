/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task Details Layout ViewModel
 *
 * Manages visibility state of the collapsible left (task history) and
 * right (changed files) sidebars in the 3-column task details layout.
 * The center panel (agent activity + instructions) is always visible.
 */

export interface TaskDetailsLayoutConfig {
  /** Whether the task history sidebar starts visible (default: true) */
  initialTaskListVisible?: boolean;
  /** Whether the changed files sidebar starts visible (default: true) */
  initialFilesVisible?: boolean;
}

export class TaskDetailsLayoutVM {
  private _isTaskListVisible: boolean;
  private _isFilesVisible: boolean;

  constructor(config?: TaskDetailsLayoutConfig) {
    this._isTaskListVisible = config?.initialTaskListVisible ?? true;
    this._isFilesVisible = config?.initialFilesVisible ?? true;
  }

  get isTaskListVisible(): boolean {
    return this._isTaskListVisible;
  }

  get isFilesVisible(): boolean {
    return this._isFilesVisible;
  }

  /** Number of visible sidebars (0, 1, or 2). */
  get visibleSidebarCount(): number {
    return (this._isTaskListVisible ? 1 : 0) + (this._isFilesVisible ? 1 : 0);
  }

  toggleTaskList(): void {
    this._isTaskListVisible = !this._isTaskListVisible;
  }

  toggleFiles(): void {
    this._isFilesVisible = !this._isFilesVisible;
  }
}
