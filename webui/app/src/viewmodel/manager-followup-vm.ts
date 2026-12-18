/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ManagerFollowupVM — encapsulates the state and transitions of the
 * "send instructions to the Manager Agent" affordance shown in the
 * task-details breadcrumb (live agents row + manager avatar with chevron
 * that opens an instructions popup).
 *
 * Design notes:
 * - **Pure VM, no Solid imports.** Methods return computed values that the
 *   hook layer wraps in signals. This keeps the unit tests deterministic
 *   and avoids any rendering dependencies.
 * - **No DOM.** Textarea focus is handled by storing the element ref the
 *   InstructionsCard hands back via its `registerPromptTextarea` callback;
 *   the hook calls `focusTextarea()` after Solid commits the popup open.
 * - **Manager submission targets the context-files inbox** (see
 *   `Long-Horizon-Task-Execution.md` §Context Files API). The default
 *   inbox name `"instructions"` matches the example in that spec.
 */

import type { ActiveAgent } from '@agent-harbor/webui-shared/components/task-details/agent-roles';
import type { SessionRole } from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';
import type { TaskSessionInfo } from '@agent-harbor/rest-client';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

// =============================================================================
// Configuration
// =============================================================================

export interface ManagerFollowupVMConfig {
  /** Initial active-agents snapshot. Hook can update later via `setActiveAgents`. */
  initialActiveAgents?: ActiveAgent[];
  /** Id of the agent the bottom InstructionsCard targets. */
  initialFocusedAgentId?: string;
  /**
   * Async submitter for "send instructions to manager". The default REST
   * wiring appends to `.ah/instructions.md`; tests can inject a stub.
   */
  submitManagerInstruction?: (text: string) => Promise<void>;
}

// =============================================================================
// Submission state — mirrors InstructionsCard's `SubmissionState`
// =============================================================================

export type ManagerSubmissionState = 'idle' | 'submitting' | 'confirmed' | 'error';

// =============================================================================
// ViewModel
// =============================================================================

export class ManagerFollowupVM {
  private _activeAgents: ActiveAgent[];
  private _focusedAgentId: string;
  private _isPopupOpen = false;
  private _submissionState: ManagerSubmissionState = 'idle';
  private _lastError: string | undefined;
  private _textareaRef: HTMLTextAreaElement | null = null;
  private _submitter: ((text: string) => Promise<void>) | undefined;

  constructor(config: ManagerFollowupVMConfig = {}) {
    this._activeAgents = config.initialActiveAgents ?? [];
    this._focusedAgentId =
      config.initialFocusedAgentId ??
      this._activeAgents.find(a => a.role !== 'manager')?.id ??
      this._activeAgents[0]?.id ??
      '';
    this._submitter = config.submitManagerInstruction;
  }

  // ---------------------------------------------------------------------------
  // Active agents
  // ---------------------------------------------------------------------------

  get activeAgents(): readonly ActiveAgent[] {
    return this._activeAgents;
  }

  /** Total number of live sessions (manager + leaves). */
  get activeAgentCount(): number {
    return this._activeAgents.length;
  }

  /** Manager session entry, or undefined if no manager is currently active. */
  get managerAgent(): ActiveAgent | undefined {
    return this._activeAgents.find(a => a.role === 'manager');
  }

  /** Non-manager active sessions (impl + reviewers + supervisor + …). */
  get leafAgents(): ActiveAgent[] {
    return this._activeAgents.filter(a => a.role !== 'manager');
  }

  setActiveAgents(agents: ActiveAgent[]): void {
    this._activeAgents = agents;
    // If the previously focused agent disappeared from the live list, fall
    // back to the first leaf (or to the manager if no leaves remain).
    if (!agents.some(a => a.id === this._focusedAgentId)) {
      const fallback = agents.find(a => a.role !== 'manager') ?? agents[0];
      this._focusedAgentId = fallback?.id ?? '';
    }
  }

  // ---------------------------------------------------------------------------
  // Focused agent (the target of the *bottom* InstructionsCard)
  // ---------------------------------------------------------------------------

  get focusedAgentId(): string {
    return this._focusedAgentId;
  }

  get focusedAgent(): ActiveAgent | undefined {
    return this._activeAgents.find(a => a.id === this._focusedAgentId);
  }

  setFocusedAgentId(id: string): void {
    if (!this._activeAgents.some(a => a.id === id)) return;
    this._focusedAgentId = id;
  }

  // ---------------------------------------------------------------------------
  // Manager popup
  // ---------------------------------------------------------------------------

  get isPopupOpen(): boolean {
    return this._isPopupOpen;
  }

  openPopup(): void {
    this._isPopupOpen = true;
  }

  closePopup(): void {
    this._isPopupOpen = false;
  }

  togglePopup(): void {
    this._isPopupOpen = !this._isPopupOpen;
  }

  // ---------------------------------------------------------------------------
  // Textarea focus
  // ---------------------------------------------------------------------------

  registerTextarea(el: HTMLTextAreaElement): void {
    this._textareaRef = el;
  }

  focusTextarea(): void {
    this._textareaRef?.focus();
  }

  // ---------------------------------------------------------------------------
  // Submission
  // ---------------------------------------------------------------------------

  get submissionState(): ManagerSubmissionState {
    return this._submissionState;
  }

  get lastError(): string | undefined {
    return this._lastError;
  }

  /** Inject the submitter at runtime (useful when the hook wires apiClient
   * after the VM is constructed). */
  setSubmitter(submitter: (text: string) => Promise<void>): void {
    this._submitter = submitter;
  }

  /**
   * Persists `text` via the configured submitter. Returns true on success.
   *
   * Closes the popup on success but leaves it open on error so the user
   * can correct + retry without losing what they typed.
   */
  async submitManagerInstruction(text: string): Promise<boolean> {
    const trimmed = text.trim();
    if (!trimmed) return false;
    if (!this._submitter) {
      this._submissionState = 'error';
      this._lastError = format(t`No manager instruction submitter configured`);
      return false;
    }

    this._submissionState = 'submitting';
    this._lastError = undefined;
    try {
      await this._submitter(trimmed);
      this._submissionState = 'confirmed';
      this._isPopupOpen = false;
      return true;
    } catch (err) {
      this._submissionState = 'error';
      this._lastError = err instanceof Error ? err.message : String(err);
      return false;
    }
  }

  resetSubmissionState(): void {
    this._submissionState = 'idle';
    this._lastError = undefined;
  }
}

// =============================================================================
// Helpers: derive ActiveAgent[] from REST data
// =============================================================================

/**
 * Coerces a status string from `TaskSessionInfo` into the ActiveAgent union.
 * Unknown values fall back to 'queued' so the avatar still renders a dot.
 */
function normaliseStatus(status: string): ActiveAgent['status'] {
  switch (status) {
    case 'running':
    case 'completed':
    case 'queued':
    case 'failed':
    case 'paused':
      return status;
    case 'stopped':
    case 'interrupted':
    case 'cancelled':
      return 'failed';
    case 'pausing':
    case 'resuming':
    case 'provisioning':
    case 'stopping':
      return 'running';
    default:
      return 'queued';
  }
}

/**
 * Returns true for roles that the WebUI surfaces as "currently active
 * sessions" the user can switch to. Manager + planning are *always* shown
 * (they're persistent and the user can wake them anytime); other roles are
 * only shown while their session is actively running.
 */
function isAlwaysOnRole(role: SessionRole | undefined): boolean {
  return role === 'manager' || role === 'planning';
}

/**
 * Projects the REST `getTaskSessions` response onto the ActiveAgent shape
 * the UI consumes. Filters out completed/cancelled leaf sessions and keeps
 * the manager + any session whose status is still actionable.
 */
export function deriveActiveAgents(sessions: readonly TaskSessionInfo[]): ActiveAgent[] {
  const out: ActiveAgent[] = [];
  for (const s of sessions) {
    const role = (s.role as SessionRole | undefined) ?? undefined;
    const status = normaliseStatus(s.status);
    const liveLeaf = status === 'running' || status === 'paused' || status === 'queued';
    if (!isAlwaysOnRole(role) && !liveLeaf) continue;
    if (!role) continue;
    out.push({
      id: s.id,
      role,
      label: deriveSessionLabel(s),
      status,
    });
  }
  return out;
}

/** A session's role, named in a session label when its prompt gives none. */
const ROLE_NAME: Record<SessionRole, Msg> = {
  manager: t({ ctx: 'session role' })`Manager`,
  startup: t({ ctx: 'session role' })`Startup`,
  implementation: t({ ctx: 'session role' })`Implementation`,
  coordinator: t({ ctx: 'session role' })`Coordinator`,
  reviewer: t({ ctx: 'session role' })`Reviewer`,
  supervisor: t({ ctx: 'session role' })`Supervisor`,
  synthesizer: t({ ctx: 'session role' })`Synthesizer`,
  research: t({ ctx: 'session role' })`Research`,
  planning: t({ ctx: 'session role' })`Planning`,
};

/** The name of `role`; a role this client does not know is shown as sent, capitalised. */
function roleName(role: string | undefined): string {
  if (role === undefined) {
    return format(
      t({
        ctx: 'session role',
        comment: 'The label of a session whose role is not known',
      })`Session`,
    );
  }
  if (Object.prototype.hasOwnProperty.call(ROLE_NAME, role)) {
    return format(ROLE_NAME[role as SessionRole]);
  }
  return role.replace(/^./, c => c.toUpperCase());
}

/**
 * Best-effort display label for a session. Prefers the prompt's first line,
 * falls back to "{Role} (iter N)" or "{Role}".
 */
function deriveSessionLabel(s: TaskSessionInfo): string {
  if (s.prompt) {
    const firstLine = s.prompt.split(/\r?\n/, 1)[0]?.trim();
    if (firstLine && firstLine.length > 0) {
      return firstLine.length <= 60 ? firstLine : `${firstLine.slice(0, 57)}…`;
    }
  }
  const role = roleName(s.role);
  const iteration = s.iteration;
  return iteration !== undefined
    ? format(
        t({
          comment: 'A session label: its role and its iteration number ("Reviewer (iter 2)").',
        })`${role} (iter ${iteration})`,
      )
    : role;
}
