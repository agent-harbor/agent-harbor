/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Marketplace page's View (EX17): the tab row, then the OSS Marketplace
 * framework (browse / install / manage) or the read-only Department
 * Connectors catalog and proposal queue, each over the page's services.
 */

import { For, Match, Switch, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { DepartmentConnectors } from '../../components/marketplace/DepartmentConnectors';
import { MarketplaceFramework } from '../../components/marketplace/MarketplaceFramework';
import { MARKETPLACE_TABS, type MarketplacePageVM } from './marketplace-page-vm';

export function MarketplacePageView(props: { vm: MarketplacePageVM }): JSX.Element {
  const vm = props.vm;
  /** Arrow keys move between tabs (https://www.w3.org/WAI/ARIA/apg/patterns/tabs/). */
  const onTabKeyDown = (event: KeyboardEvent) => {
    const next = vm.tabAfterKey(event.key);
    if (!next) return;
    vm.setTab(next);
    document.getElementById(`marketplace-tab-${next}`)?.focus();
    event.preventDefault();
  };
  return (
    <>
      <div class="mx-auto max-w-5xl px-4 pt-4">
        <div
          role="tablist"
          aria-label={format(t`Marketplace sections`)}
          class="flex gap-1 border-b border-bdr-subtle"
        >
          <For each={MARKETPLACE_TABS}>
            {entry => (
              <button
                type="button"
                role="tab"
                id={`marketplace-tab-${entry.id}`}
                aria-selected={vm.tab() === entry.id}
                aria-controls={`marketplace-panel-${entry.id}`}
                tabIndex={vm.tab() === entry.id ? 0 : -1}
                onClick={() => vm.setTab(entry.id)}
                onKeyDown={onTabKeyDown}
                class="tab -mb-px"
              >
                {format(entry.label)}
              </button>
            )}
          </For>
        </div>
      </div>
      <Switch>
        <Match when={vm.tab() === 'extensions'}>
          <div
            role="tabpanel"
            id="marketplace-panel-extensions"
            aria-labelledby="marketplace-tab-extensions"
          >
            <MarketplaceFramework api={vm.services.extensions} />
          </div>
        </Match>
        <Match when={vm.tab() === 'department-connectors'}>
          <div
            role="tabpanel"
            id="marketplace-panel-department-connectors"
            aria-labelledby="marketplace-tab-department-connectors"
            class="mx-auto max-w-5xl px-4 py-6"
          >
            <h1 class="mb-3 text-xl font-semibold text-heading">
              {format(t`Department Connectors`)}
            </h1>
            <DepartmentConnectors services={vm.services.connectors} />
          </div>
        </Match>
      </Switch>
    </>
  );
}
