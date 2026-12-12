/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The main session's model, as the instructions card's centre group shows and
 * changes it (the operator, 2026-11-19: "[model | $spent ◔] [N halts
 * prevented]"; a click on the model opens the model dialog, on the spend the
 * spend popup with the spend per model, sub-agents included).
 *
 * Changing the model within the same agent software is a live switch
 * (specs/Agent-Session-Supervision.md: `RunningAgent::set_model`, `POST
 * /api/v1/sessions/{id}/model`). Changing the agent software is the
 * restart-backed profile transition: the session is stopped and resumed under
 * the other agent, after a preflight of context fidelity, so the dialog asks
 * for a confirmation first and says that some tool history may not carry over.
 *
 * The service is injected: production over the REST routes, Storybook over
 * the stand-in. The VM holds the dialog's state; it words nothing it is not
 * given.
 */

import { createSignal, type Accessor } from 'solid-js';

import type { SessionUsageSummary } from '@agent-harbor/rest-client';
import { formatMicroUsd } from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/**
 * One model an agent software can run, by its id: the views name it through
 * the one mapping (`modelLabel`, assets/model-names.json), the id in its tooltip.
 */
export interface ModelChoice {
  id: string;
}

/** An agent software (Claude Code, Codex, …) and its models. */
export interface AgentSoftware {
  id: string;
  name: string;
  models: ModelChoice[];
}

/** What the session runs now, and what it could run. */
export interface ModelCatalog {
  current: { agentId: string; modelId: string };
  agents: AgentSoftware[];
}

/** The spend of one model in the session's tree: the main session's and the sub-agents'. */
export interface ModelSpend {
  /** The model's id (named through `modelLabel`, the id in the tooltip). */
  model: string;
  /**
   * The model's total, as the cost popup words money (`$0.41`): an API-rate
   * equivalent, which the table's heading labels (WUI-AREQ1).
   */
  total: string;
  /** Who used it: the main session and each sub-agent, with their share. */
  parts: { who: string; subAgent: boolean; cost: string }[];
}

export interface SessionModelsService {
  /**
   * Whether the server lists the models and switches them: false until a
   * route serves them, and the model name is then plain text, not a trigger
   * of a dialog that can only fail.
   */
  available(): boolean;
  /** The catalog for a session: its agent and model, the agents and their models. */
  catalog(sessionId: string): Promise<ModelCatalog>;
  /** Switches the model within the session's agent software (live). */
  switchModel(sessionId: string, modelId: string): Promise<void>;
  /** Stops the session and resumes it under another agent software and model. */
  switchAgent(sessionId: string, agentId: string, modelId: string): Promise<void>;
  /**
   * The spend per model of the session and its sub-agents (the spend popup's
   * one per-model table); null when unknown.
   */
  spendByModel(sessionId: string): Promise<ModelSpend[] | null>;
}

/**
 * The per-model table from the session's usage summary alone: one row per
 * model with its API-equivalent total. The summary does not split a model's
 * cost between the main session and the sub-agents, so the rows have no
 * parts until a route serves that split.
 */
export function spendByModelFromSummary(summary: SessionUsageSummary): ModelSpend[] {
  return summary.cost.byModel.map(row => ({
    model: row.key,
    total: formatMicroUsd(row.apiEquivalentMicroUsd),
    parts: [],
  }));
}

export type ModelDialogStep = 'choose' | 'confirm' | 'switching';

export interface ModelSwitchVMOptions {
  /** The dialog opens with the page (a story's), at this step. */
  initialStep?: 'choose' | 'confirm';
  /** With `initialStep: 'confirm'`: the agent and model chosen. */
  initialChoice?: { agentId: string; modelId: string };
}

/** The model dialog's state over the injected service. */
export function createModelSwitchVM(
  service: SessionModelsService | undefined,
  sessionId: Accessor<string | undefined>,
  options: ModelSwitchVMOptions = {},
) {
  const [catalog, setCatalog] = createSignal<ModelCatalog | null>(null);
  const [open, setOpen] = createSignal(false);
  const [step, setStep] = createSignal<ModelDialogStep>('choose');
  const [agentId, setAgentId] = createSignal<string | null>(null);
  const [modelId, setModelId] = createSignal<string | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  const [spend, setSpend] = createSignal<ModelSpend[] | null>(null);

  const message = (cause: unknown) => (cause instanceof Error ? cause.message : String(cause));
  // A story's dialog opens once the first catalog is read.
  let pendingInitial: ModelSwitchVMOptions | null = options.initialStep ? options : null;

  const load = async () => {
    const id = sessionId();
    if (!service || !service.available() || !id) return;
    try {
      const read = await service.catalog(id);
      setCatalog(read);
      if (pendingInitial) {
        const initial = pendingInitial;
        pendingInitial = null;
        setStep('choose');
        setAgentId(initial.initialChoice?.agentId ?? read.current.agentId);
        setModelId(initial.initialChoice?.modelId ?? read.current.modelId);
        setOpen(true);
        if (initial.initialStep === 'confirm' && changesAgent()) setStep('confirm');
      }
      return read;
    } catch (cause) {
      const reason = message(cause);
      setError(
        format(
          t({
            comment: 'reason says why the models could not be read',
          })`The models could not be read: ${reason}`,
        ),
      );
      return undefined;
    }
  };
  // The spend comes from the session's usage-summary stream, which the page feeds in
  // (WPAR-AREQ1: one stream, no one-shot usage-summary read); null hides the table.
  const applySpend = (rows: ModelSpend[] | null) => setSpend(rows);

  const agents = () => catalog()?.agents ?? [];
  const currentAgent = () => agents().find(a => a.id === catalog()?.current.agentId);
  const currentModel = () =>
    currentAgent()?.models.find(m => m.id === catalog()?.current.modelId) ?? null;
  const chosenAgent = () => agents().find(a => a.id === agentId()) ?? currentAgent();
  /** The chosen agent differs from the session's: a stop and resume. */
  const changesAgent = () => !!agentId() && agentId() !== catalog()?.current.agentId;
  const canApply = () => {
    const cat = catalog();
    if (!cat || !modelId() || step() === 'switching') return false;
    return changesAgent() || modelId() !== cat.current.modelId;
  };

  const openDialog = async () => {
    setError(null);
    setStep('choose');
    setOpen(true);
    const read = catalog() ?? (await load());
    if (read) {
      setAgentId(read.current.agentId);
      setModelId(read.current.modelId);
    }
  };
  const close = () => {
    if (step() === 'switching') return;
    setOpen(false);
    setError(null);
  };
  const chooseAgent = (id: string) => {
    setAgentId(id);
    const agent = agents().find(a => a.id === id);
    // The session's model when it stays on its agent; else the agent's first.
    const keep = id === catalog()?.current.agentId ? catalog()?.current.modelId : undefined;
    setModelId(keep ?? agent?.models[0]?.id ?? null);
  };
  /** Switch: a live model switch at once; another agent asks for the confirmation first. */
  const apply = async () => {
    if (!canApply()) return;
    if (changesAgent() && step() === 'choose') {
      setStep('confirm');
      return;
    }
    const id = sessionId();
    if (!service || !id) return;
    const target = { agentId: agentId()!, modelId: modelId()! };
    const back = step();
    setStep('switching');
    setError(null);
    try {
      if (changesAgent()) await service.switchAgent(id, target.agentId, target.modelId);
      else await service.switchModel(id, target.modelId);
      setCatalog(cat => (cat ? { ...cat, current: target } : cat));
      setStep('choose');
      setOpen(false);
    } catch (cause) {
      setStep(back);
      setError(message(cause));
    }
  };
  const backToChoice = () => {
    setStep('choose');
    setError(null);
  };

  return {
    available: () => !!service && service.available(),
    load,
    applySpend,
    catalog,
    spend,
    currentModel,
    currentAgent,
    open,
    step,
    agents,
    agentId,
    modelId,
    chosenAgent,
    changesAgent,
    canApply,
    error,
    openDialog,
    close,
    chooseAgent,
    chooseModel: setModelId,
    apply,
    backToChoice,
  };
}

export type ModelSwitchVM = ReturnType<typeof createModelSwitchVM>;
