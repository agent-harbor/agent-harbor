/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure reactive ViewModel and canonical agent catalog for the Onboarding
 * Advanced Settings dialog (specs/User-Onboarding.md § Advanced settings).
 *
 * Every third-party agent ID here matches `SessionFileAgent::as_str()` in
 * `crates/ah-cli/src/session_file_cmd.rs` and
 * `THIRD_PARTY_SESSION_IMPORT_AGENTS` in `crates/ah-core/src/onboard/types.rs`
 * 1-to-1. The default selection is `"Import all"` (all supported third-party
 * agents checked) so users who complete onboarding without ever opening
 * Advanced settings get their existing sessions imported automatically.
 */

import { createSignal } from 'solid-js';

/** One supported third-party agent whose existing local sessions can be imported. */
export interface ThirdPartySessionImportAgent {
  /** Canonical `SessionFileAgent` identifier (e.g. `"claude-code"`, `"codex"`). */
  readonly id: ThirdPartySessionImportAgentId;
  /** Human-readable display label shown in the tree. */
  readonly label: string;
}

/**
 * Canonical catalog of third-party agents supported by
 * `crates/ah-cli/src/session_import.rs`.
 */
export const THIRD_PARTY_SESSION_IMPORT_AGENTS = [
  { id: 'claude-code', label: 'Claude Code' },
  { id: 'codex', label: 'Codex' },
  { id: 'cursor', label: 'Cursor' },
  { id: 'opencode', label: 'OpenCode' },
  { id: 'antigravity', label: 'Antigravity' },
  { id: 'gemini', label: 'Gemini CLI' },
  { id: 'copilot', label: 'GitHub Copilot CLI' },
  { id: 'copilot-chat', label: 'VS Code Copilot Chat' },
  { id: 'windsurf', label: 'Windsurf' },
  { id: 'zed', label: 'Zed' },
  { id: 'goose', label: 'Goose' },
  { id: 'grok', label: 'Grok' },
  { id: 'qwen', label: 'Qwen Code' },
  { id: 'muse', label: 'Muse Code' },
  { id: 'zcode', label: 'ZCode' },
  { id: 'minimax-code', label: 'MiniMax Code' },
] as const;

export type ThirdPartySessionImportAgentId =
  (typeof THIRD_PARTY_SESSION_IMPORT_AGENTS)[number]['id'];

const CANONICAL_IDS: readonly ThirdPartySessionImportAgentId[] =
  THIRD_PARTY_SESSION_IMPORT_AGENTS.map(agent => agent.id);
const CANONICAL_ID_SET: ReadonlySet<string> = new Set(CANONICAL_IDS);

/** Persisted / wire selection for third-party session import on onboarding completion. */
export interface SessionImportSelection {
  /** Whether importing existing third-party agent sessions is enabled. */
  enabled: boolean;
  /**
   * Canonical third-party agent IDs selected for import.
   * Empty when `enabled` is `false`.
   */
  agents: ThirdPartySessionImportAgentId[];
}

/** Tri-state status of the root "Import existing sessions" tree checkbox. */
export type TreeCheckState = 'all' | 'some' | 'none';

/** Returns a fresh `"Import all"` selection (the default when Advanced settings is untouched). */
export function defaultSessionImportSelection(): SessionImportSelection {
  return {
    enabled: true,
    agents: [...CANONICAL_IDS],
  };
}

/** Normalize an arbitrary selection into canonical order, dropping unknown IDs. */
export function normalizeSessionImportSelection(
  input?: { enabled?: boolean; agents?: readonly string[] } | null,
): SessionImportSelection {
  if (!input) return defaultSessionImportSelection();
  if (input.enabled === false) {
    return { enabled: false, agents: [] };
  }
  if (!Array.isArray(input.agents)) {
    return defaultSessionImportSelection();
  }
  const chosen = new Set(input.agents.filter(id => CANONICAL_ID_SET.has(id)));
  const ordered = CANONICAL_IDS.filter(id => chosen.has(id));
  return {
    enabled: ordered.length > 0,
    agents: ordered,
  };
}

/** Request payload shape for `POST /api/onboard/complete`. */
export interface OnboardCompletePayload {
  session_import: {
    enabled: boolean;
    agents: ThirdPartySessionImportAgentId[];
  };
}

/** Build the `POST /api/onboard/complete` request body from a selection. */
export function toOnboardCompletePayload(
  selection: SessionImportSelection,
): OnboardCompletePayload {
  const normalized = normalizeSessionImportSelection(selection);
  return {
    session_import: {
      enabled: normalized.enabled,
      agents: normalized.agents,
    },
  };
}

export interface OnboardingAdvancedSettingsOptions {
  /** Initial selection (defaults to `"Import all"`). */
  initialSelection?: { enabled?: boolean; agents?: readonly string[] } | null;
  /** Whether the agent tree starts expanded (defaults to `false`). */
  initialExpanded?: boolean;
  /** Invoked whenever the user changes the session import selection. */
  onSelectionChange?: (selection: SessionImportSelection) => void;
}

export interface OnboardingAdvancedSettingsVM {
  readonly agents: readonly ThirdPartySessionImportAgent[];
  readonly totalCount: number;
  isOpen: () => boolean;
  open: () => void;
  close: () => void;
  expanded: () => boolean;
  toggleExpanded: () => void;
  setExpanded: (expanded: boolean) => void;
  selectedAgents: () => ReadonlySet<ThirdPartySessionImportAgentId>;
  selectedCount: () => number;
  isAgentSelected: (id: ThirdPartySessionImportAgentId) => boolean;
  parentCheckState: () => TreeCheckState;
  isCustomized: () => boolean;
  toggleAll: () => void;
  toggleAgent: (id: ThirdPartySessionImportAgentId) => void;
  resetToDefault: () => void;
  applySelection: (next?: { enabled?: boolean; agents?: readonly string[] } | null) => void;
  selection: () => SessionImportSelection;
}

export function createOnboardingAdvancedSettingsVM(
  options: OnboardingAdvancedSettingsOptions = {},
): OnboardingAdvancedSettingsVM {
  const initial = normalizeSessionImportSelection(options.initialSelection);
  const [isOpen, setIsOpen] = createSignal(false);
  const [expanded, setExpanded] = createSignal(options.initialExpanded ?? false);
  const [selectedSet, setSelectedSet] = createSignal<ReadonlySet<ThirdPartySessionImportAgentId>>(
    new Set(initial.agents),
  );

  const totalCount = THIRD_PARTY_SESSION_IMPORT_AGENTS.length;

  const selectedCount = (): number => selectedSet().size;

  const parentCheckState = (): TreeCheckState => {
    const count = selectedCount();
    if (count === 0) return 'none';
    if (count === totalCount) return 'all';
    return 'some';
  };

  const selection = (): SessionImportSelection => {
    const current = selectedSet();
    const ordered = CANONICAL_IDS.filter(id => current.has(id));
    return {
      enabled: ordered.length > 0,
      agents: ordered,
    };
  };

  const isCustomized = (): boolean => parentCheckState() !== 'all';

  const commit = (next: ReadonlySet<ThirdPartySessionImportAgentId>) => {
    setSelectedSet(next);
    options.onSelectionChange?.(selection());
  };

  return {
    agents: THIRD_PARTY_SESSION_IMPORT_AGENTS,
    totalCount,
    isOpen,
    open: () => setIsOpen(true),
    close: () => setIsOpen(false),
    expanded,
    toggleExpanded: () => setExpanded(prev => !prev),
    setExpanded,
    selectedAgents: selectedSet,
    selectedCount,
    isAgentSelected: id => selectedSet().has(id),
    parentCheckState,
    isCustomized,
    toggleAll: () => {
      if (parentCheckState() === 'all') {
        commit(new Set());
      } else {
        commit(new Set(CANONICAL_IDS));
      }
    },
    toggleAgent: id => {
      const next = new Set(selectedSet());
      if (next.has(id)) next.delete(id);
      else next.add(id);
      commit(next);
    },
    resetToDefault: () => {
      commit(new Set(CANONICAL_IDS));
    },
    applySelection: next => {
      const normalized = normalizeSessionImportSelection(next);
      setSelectedSet(new Set(normalized.agents));
    },
    selection,
  };
}
