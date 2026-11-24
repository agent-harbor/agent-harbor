/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX17 — the in-app Marketplace route. Renders the OSS Marketplace FRAMEWORK
 * (browse / install / manage) unconditionally: the framework is OSS-available,
 * so this route is NOT gated behind `PlatformOnly`. The commercial
 * paid-purchase / entitlement flow lives in the portal `MarketplacePage`
 * (`portal/marketplace.tsx`), the only surface still wrapped in `PlatformOnly`.
 *
 * Its second tab is the read-only **Department Connectors** catalog and
 * proposal queue (Department SaaS Connectors M6,
 * `specs/Department-SaaS-Connectors.md` "WebUI Surface").
 */

import { Title } from '@solidjs/meta';
import { createSignal, For, Match, Switch } from 'solid-js';
import { MarketplaceFramework } from '~/components/marketplace/MarketplaceFramework';
import { DepartmentConnectors } from '~/components/marketplace/DepartmentConnectors';

type MarketplaceTab = 'extras' | 'department-connectors';

const TABS: ReadonlyArray<{ id: MarketplaceTab; label: string }> = [
  { id: 'extras', label: 'Extras' },
  { id: 'department-connectors', label: 'Department Connectors' },
];

export default function MarketplaceRoute() {
  const [tab, setTab] = createSignal<MarketplaceTab>('extras');

  /** Arrow keys move between tabs, as the WAI-ARIA tabs pattern specifies
   *  (https://www.w3.org/WAI/ARIA/apg/patterns/tabs/). */
  const onTabKeyDown = (event: KeyboardEvent) => {
    if (event.key !== 'ArrowRight' && event.key !== 'ArrowLeft') return;
    const index = TABS.findIndex(entry => entry.id === tab());
    const step = event.key === 'ArrowRight' ? 1 : TABS.length - 1;
    const next = TABS[(index + step) % TABS.length]!;
    setTab(next.id);
    document.getElementById(`marketplace-tab-${next.id}`)?.focus();
    event.preventDefault();
  };

  return (
    <>
      <Title>Marketplace — Agent Harbor</Title>
      <div class="mx-auto max-w-5xl px-4 pt-4">
        <div
          role="tablist"
          aria-label="Marketplace sections"
          class="flex gap-1 border-b border-bdr-subtle"
        >
          <For each={TABS}>
            {entry => (
              <button
                type="button"
                role="tab"
                id={`marketplace-tab-${entry.id}`}
                aria-selected={tab() === entry.id}
                aria-controls={`marketplace-panel-${entry.id}`}
                tabIndex={tab() === entry.id ? 0 : -1}
                onClick={() => setTab(entry.id)}
                onKeyDown={onTabKeyDown}
                class={`cursor-pointer rounded-t border-b-2 px-3 py-1.5 text-sm focus-visible:ring-2 focus-visible:ring-brand-primary ${
                  tab() === entry.id
                    ? 'border-brand-primary text-heading'
                    : 'border-transparent text-secondary hover:text-heading'
                }`}
              >
                {entry.label}
              </button>
            )}
          </For>
        </div>
      </div>
      <Switch>
        <Match when={tab() === 'extras'}>
          <div
            role="tabpanel"
            id="marketplace-panel-extras"
            aria-labelledby="marketplace-tab-extras"
          >
            <MarketplaceFramework />
          </div>
        </Match>
        <Match when={tab() === 'department-connectors'}>
          <div
            role="tabpanel"
            id="marketplace-panel-department-connectors"
            aria-labelledby="marketplace-tab-department-connectors"
            class="mx-auto max-w-5xl px-4 py-6"
          >
            <h1 class="mb-3 text-xl font-semibold text-heading">Department Connectors</h1>
            <DepartmentConnectors />
          </div>
        </Match>
      </Switch>
    </>
  );
}
