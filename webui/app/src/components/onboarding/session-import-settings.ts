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
  readonly id: string;
  /** Human-readable display label shown in the tree. */
  readonly label: string;
}

/** Wire entry returned in `GET /api/onboard/status` `session_import.supported_agents`. */
export interface SupportedSessionImportAgentWire {
  readonly id: string;
  readonly display_name: string;
}

/** Input accepted when hydrating selection and/or catalog from `GET /api/onboard/status`. */
export interface SessionImportSelectionInput {
  enabled?: boolean;
  agents?: readonly string[];
  supported_agents?: readonly SupportedSessionImportAgentWire[];
}

/**
 * Canonical fallback catalog of third-party agents supported by
 * `crates/ah-cli/src/session_import.rs`. When `GET /api/onboard/status`
 * provides `session_import.supported_agents`, the ViewModel hydrates directly
 * from that server-reported registry.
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

const CANONICAL_IDS: readonly string[] = THIRD_PARTY_SESSION_IMPORT_AGENTS.map(agent => agent.id);

function normalizeCatalog(
  supportedAgents?: readonly SupportedSessionImportAgentWire[],
): readonly ThirdPartySessionImportAgent[] {
  if (!Array.isArray(supportedAgents) || supportedAgents.length === 0) {
    return THIRD_PARTY_SESSION_IMPORT_AGENTS;
  }
  const seen = new Set<string>();
  const catalog: ThirdPartySessionImportAgent[] = [];
  for (const entry of supportedAgents) {
    const id = typeof entry?.id === 'string' ? entry.id.trim() : '';
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const label =
      typeof entry?.display_name === 'string' && entry.display_name.trim()
        ? entry.display_name.trim()
        : id;
    catalog.push({ id, label });
  }
  return catalog.length > 0 ? catalog : THIRD_PARTY_SESSION_IMPORT_AGENTS;
}

/** Persisted / wire selection for third-party session import on onboarding completion. */
export interface SessionImportSelection {
  /** Whether importing existing third-party agent sessions is enabled. */
  enabled: boolean;
  /**
   * Canonical third-party agent IDs selected for import.
   * Empty when `enabled` is `false`.
   */
  agents: string[];
}

/** Tri-state status of the root "Import existing sessions" tree checkbox. */
export type TreeCheckState = 'all' | 'some' | 'none';

/** Returns a fresh `"Import all"` selection (the default when Advanced settings is untouched). */
export function defaultSessionImportSelection(
  catalog: readonly ThirdPartySessionImportAgent[] = THIRD_PARTY_SESSION_IMPORT_AGENTS,
): SessionImportSelection {
  return {
    enabled: true,
    agents: catalog.map(agent => agent.id),
  };
}

/** Normalize an arbitrary selection into canonical order, dropping unknown IDs. */
export function normalizeSessionImportSelection(
  input?: { enabled?: boolean; agents?: readonly string[] } | null,
  catalog: readonly ThirdPartySessionImportAgent[] = THIRD_PARTY_SESSION_IMPORT_AGENTS,
): SessionImportSelection {
  const catalogIds = catalog.map(agent => agent.id);
  if (!input) return defaultSessionImportSelection(catalog);
  if (input.enabled === false) {
    return { enabled: false, agents: [] };
  }
  if (!Array.isArray(input.agents)) {
    return defaultSessionImportSelection(catalog);
  }
  const catalogIdSet = new Set(catalogIds);
  const chosen = new Set(input.agents.filter(id => catalogIdSet.has(id)));
  const ordered = catalogIds.filter(id => chosen.has(id));
  return {
    enabled: ordered.length > 0,
    agents: ordered,
  };
}

/** Request payload shape for `POST /api/onboard/complete`. */
export interface OnboardCompletePayload {
  session_import: {
    enabled: boolean;
    agents: string[];
  };
}

/** Build the `POST /api/onboard/complete` request body from a selection. */
export function toOnboardCompletePayload(
  selection: SessionImportSelection,
  catalog?: readonly ThirdPartySessionImportAgent[],
): OnboardCompletePayload {
  if (catalog) {
    const normalized = normalizeSessionImportSelection(selection, catalog);
    return {
      session_import: {
        enabled: normalized.enabled,
        agents: normalized.agents,
      },
    };
  }
  if (!selection.enabled) {
    return { session_import: { enabled: false, agents: [] } };
  }
  const seen = new Set<string>();
  const cleaned: string[] = [];
  for (const raw of selection.agents) {
    const id = raw.trim();
    if (id && !seen.has(id)) {
      seen.add(id);
      cleaned.push(id);
    }
  }
  const canonicalSet = new Set(CANONICAL_IDS);
  const canonicalOrdered = CANONICAL_IDS.filter(id => seen.has(id));
  const extra = cleaned.filter(id => !canonicalSet.has(id));
  const agents = [...canonicalOrdered, ...extra];
  return {
    session_import: {
      enabled: agents.length > 0,
      agents,
    },
  };
}

export interface OnboardingAdvancedSettingsOptions {
  /** Initial selection (defaults to `"Import all"`). */
  initialSelection?: SessionImportSelectionInput | null;
  /** Whether the agent tree starts expanded (defaults to `false`). */
  initialExpanded?: boolean;
  /** Invoked whenever the user changes the session import selection. */
  onSelectionChange?: (selection: SessionImportSelection) => void;
}

export interface OnboardingAdvancedSettingsVM {
  agents: () => readonly ThirdPartySessionImportAgent[];
  totalCount: () => number;
  isOpen: () => boolean;
  open: () => void;
  close: () => void;
  expanded: () => boolean;
  toggleExpanded: () => void;
  setExpanded: (expanded: boolean) => void;
  selectedAgents: () => ReadonlySet<string>;
  selectedCount: () => number;
  isAgentSelected: (id: string) => boolean;
  parentCheckState: () => TreeCheckState;
  isCustomized: () => boolean;
  toggleAll: () => void;
  toggleAgent: (id: string) => void;
  resetToDefault: () => void;
  applySelection: (next?: SessionImportSelectionInput | null) => void;
  selection: () => SessionImportSelection;
}

export function createOnboardingAdvancedSettingsVM(
  options: OnboardingAdvancedSettingsOptions = {},
): OnboardingAdvancedSettingsVM {
  const initialCatalog = normalizeCatalog(options.initialSelection?.supported_agents);
  const initial = normalizeSessionImportSelection(options.initialSelection, initialCatalog);
  const [catalog, setCatalog] =
    createSignal<readonly ThirdPartySessionImportAgent[]>(initialCatalog);
  const [isOpen, setIsOpen] = createSignal(false);
  const [expanded, setExpanded] = createSignal(options.initialExpanded ?? false);
  const [selectedSet, setSelectedSet] = createSignal<ReadonlySet<string>>(new Set(initial.agents));

  const totalCount = (): number => catalog().length;

  const selectedCount = (): number => selectedSet().size;

  const parentCheckState = (): TreeCheckState => {
    const count = selectedCount();
    if (count === 0) return 'none';
    if (count === totalCount()) return 'all';
    return 'some';
  };

  const selection = (): SessionImportSelection => {
    const current = selectedSet();
    const ordered = catalog()
      .map(agent => agent.id)
      .filter(id => current.has(id));
    return {
      enabled: ordered.length > 0,
      agents: ordered,
    };
  };

  const isCustomized = (): boolean => parentCheckState() !== 'all';

  const commit = (next: ReadonlySet<string>) => {
    setSelectedSet(next);
    options.onSelectionChange?.(selection());
  };

  return {
    agents: catalog,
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
        commit(new Set(catalog().map(agent => agent.id)));
      }
    },
    toggleAgent: id => {
      const next = new Set(selectedSet());
      if (next.has(id)) next.delete(id);
      else next.add(id);
      commit(next);
    },
    resetToDefault: () => {
      commit(new Set(catalog().map(agent => agent.id)));
    },
    applySelection: next => {
      const nextCatalog =
        next?.supported_agents && next.supported_agents.length > 0
          ? normalizeCatalog(next.supported_agents)
          : catalog();
      setCatalog(nextCatalog);
      const normalized = normalizeSessionImportSelection(next, nextCatalog);
      setSelectedSet(new Set(normalized.agents));
    },
    selection,
  };
}

// Re-export canonical IDs for internal tests that assert 1-to-1 catalog alignment.
export { CANONICAL_IDS };
