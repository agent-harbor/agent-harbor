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

import { format, t } from '../../../l10n';
import {
  fullSelectionLabel,
  type ContractionPanelVM,
} from '../../../viewmodel/task-details-contraction-vm.js';
import { ActivityCard } from '../ActivityCard.js';
import { MESSAGE_SLOTS, SlottedText } from '../../common/message-slot.js';

export interface ContractionPanelProps {
  panel: ContractionPanelVM;
}

const copyText = (text: string) => {
  if (typeof navigator !== 'undefined' && navigator.clipboard) {
    void navigator.clipboard.writeText(text).catch(() => undefined);
  }
};

/**
 * "removed <repository>: <reason>", the canonical record line in the current
 * locale, with the repository and the reason in their own elements.
 */
function removedLine(): string {
  const repository = MESSAGE_SLOTS[0];
  const reason = MESSAGE_SLOTS[1];
  return format(
    t({
      comment:
        'A contraction record line. repository: a repository removed from the session; reason: why it was removed',
    })`removed ${repository}: ${reason}`,
  );
}

export function ContractionPanel(props: ContractionPanelProps): JSX.Element {
  const [open, setOpen] = createSignal(false);
  const remaining = () => {
    const repositories = props.panel.remainingRepositories.join(', ');
    return format(
      t({
        comment:
          'A contraction record line. repositories: the comma-separated repositories the session keeps',
      })`remaining ${repositories}`,
    );
  };
  return (
    <div
      data-testid="contraction-panel"
      data-full-selection={props.panel.fullSelection ? 'true' : 'false'}
    >
      <ActivityCard
        type="started"
        title={format(t({ ctx: 'workspace contraction record' })`Contraction`)}
        timestamp=""
        onCopy={() => copyText(props.panel.lines.join('\n'))}
        onExpand={setOpen}
        collapsedBodyClass=""
      >
        <p class="text-xs text-secondary" data-testid="contraction-summary">
          <code
            class="font-mono text-[11px] text-brand"
            dir="ltr"
            data-testid="contraction-starting-point"
          >
            {props.panel.startingPoint}
          </code>
          <span class="mx-1 text-muted">·</span>
          <span class="font-mono text-[11px]" dir="ltr" data-testid="contraction-cache-mode">
            {props.panel.cacheMode}
          </span>
          <span class="mx-1 text-muted">·</span>
          <span data-testid="contraction-remaining">{remaining()}</span>
        </p>
        <Show
          when={!props.panel.fullSelection}
          fallback={
            <p class="mt-1 text-[11px] text-secondary" data-testid="contraction-full-selection">
              {fullSelectionLabel()}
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
                  <SlottedText
                    text={removedLine()}
                    wrapText={text => <span class="text-muted">{text}</span>}
                    slots={[
                      () => (
                        <code
                          class="font-mono text-status-warning"
                          dir="ltr"
                          data-testid="contraction-removed-repository-name"
                        >
                          {removed.repository}
                        </code>
                      ),
                      () => (
                        <span
                          class="text-secondary"
                          dir="auto"
                          data-testid="contraction-removed-repository-reason"
                        >
                          {removed.reason}
                        </span>
                      ),
                    ]}
                  />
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
            <dt class="text-muted">{format(t({ ctx: 'starting point detail' })`Artifact`)}</dt>
            <dd class="min-w-0 break-all font-mono text-secondary" dir="ltr">
              {props.panel.artifact}
            </dd>
            <For each={props.panel.removedArtifacts}>
              {artifact => (
                <>
                  <dt class="text-muted">{format(t`Removed artifact`)}</dt>
                  <dd class="min-w-0 break-all font-mono text-secondary" dir="ltr">
                    {artifact}
                  </dd>
                </>
              )}
            </For>
            <For each={props.panel.rebuiltArtifacts}>
              {artifact => (
                <>
                  <dt class="text-muted">{format(t`Rebuilt artifact`)}</dt>
                  <dd class="min-w-0 break-all font-mono text-secondary" dir="ltr">
                    {artifact}
                  </dd>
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
