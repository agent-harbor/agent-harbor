/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ContractionPanel -- the session's contraction record, right after the
 * STARTED event at the top of the activity timeline
 * (specs/WebUI-Task-Details-Page.md, "The contraction record"). It names the
 * starting point and its cache mode, the repositories the session keeps, and
 * each removed repository with why it was removed; for the full selection it
 * says nothing was removed, in the canonical words of the contraction record
 * (`ContractContraction::display_lines`, shared with the CLI and the TUI:
 * "removed <repo>: <reason>", "full selection: nothing removed",
 * "remaining …"). The removed repositories are always shown, never
 * behind the expand control: they are what the operator needs to know about
 * the session's workspace. The artifacts are behind it.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import {
  FULL_SELECTION_LABEL,
  type ContractionPanelVM,
} from '../../../viewmodel/task-details-contraction-vm.js';
import { ActivityCard } from '../ActivityCard.js';

export interface ContractionPanelProps {
  panel: ContractionPanelVM;
}

const copyText = (text: string) => {
  if (typeof navigator !== 'undefined' && navigator.clipboard) {
    void navigator.clipboard.writeText(text).catch(() => undefined);
  }
};

export function ContractionPanel(props: ContractionPanelProps): JSX.Element {
  const [open, setOpen] = createSignal(false);
  return (
    <div
      data-testid="contraction-panel"
      data-full-selection={props.panel.fullSelection ? 'true' : 'false'}
    >
      <ActivityCard
        type="started"
        title="Contraction"
        timestamp=""
        onCopy={() => copyText(props.panel.lines.join('\n'))}
        onExpand={setOpen}
        collapsedBodyClass=""
      >
        <p class="text-xs text-secondary" data-testid="contraction-summary">
          <code class="font-mono text-[11px] text-brand" data-testid="contraction-starting-point">
            {props.panel.startingPoint}
          </code>
          <span class="mx-1 text-muted">·</span>
          <span class="font-mono text-[11px]" data-testid="contraction-cache-mode">
            {props.panel.cacheMode}
          </span>
          <span class="mx-1 text-muted">·</span>
          <span data-testid="contraction-remaining">
            remaining {props.panel.remainingRepositories.join(', ')}
          </span>
        </p>
        <Show
          when={!props.panel.fullSelection}
          fallback={
            <p class="mt-1 text-[11px] text-secondary" data-testid="contraction-full-selection">
              {FULL_SELECTION_LABEL}
            </p>
          }
        >
          <ul class="mt-1 text-[11px]" data-testid="contraction-removed-repositories">
            <For each={props.panel.removedRepositories}>
              {removed => (
                <li
                  data-testid="contraction-removed-repository"
                  data-repository={removed.repository}
                >
                  <span class="text-muted">removed </span>
                  <code
                    class="font-mono text-status-warning"
                    data-testid="contraction-removed-repository-name"
                  >
                    {removed.repository}
                  </code>
                  <span class="text-muted">: </span>
                  <span class="text-secondary" data-testid="contraction-removed-repository-reason">
                    {removed.reason}
                  </span>
                </li>
              )}
            </For>
          </ul>
        </Show>
        <Show
          when={
            open() &&
            (props.panel.removedArtifacts.length > 0 || props.panel.rebuiltArtifacts.length > 0)
          }
        >
          <dl
            class="mt-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 text-[11px]"
            data-testid="contraction-artifacts"
          >
            <dt class="text-muted">Artifact</dt>
            <dd class="min-w-0 break-all font-mono text-secondary">{props.panel.artifact}</dd>
            <For each={props.panel.removedArtifacts}>
              {artifact => (
                <>
                  <dt class="text-muted">Removed artifact</dt>
                  <dd class="min-w-0 break-all font-mono text-secondary">{artifact}</dd>
                </>
              )}
            </For>
            <For each={props.panel.rebuiltArtifacts}>
              {artifact => (
                <>
                  <dt class="text-muted">Rebuilt artifact</dt>
                  <dd class="min-w-0 break-all font-mono text-secondary">{artifact}</dd>
                </>
              )}
            </For>
          </dl>
        </Show>
      </ActivityCard>
    </div>
  );
}

export default ContractionPanel;
