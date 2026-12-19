/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls` (specs/WebUI-PRD.md WCALL-AREQ7): the call history in the browse
 * page's frame ({@link BrowsePageFrame}), with the calls while they load, a
 * retry when they could not be read, and a failed mark said in words. It reads
 * only its ViewModel (WTA-AREQ6).
 */

import { Match, Show, Switch, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { BrowsePageFrame } from '../../components/browse-page/BrowsePageFrame';
import { CallHistory } from '../../components/calls/CallHistory';
import type { CallsPageVM } from './calls-page-vm';

export function CallsPageView(props: { vm: CallsPageVM }): JSX.Element {
  const vm = props.vm;
  const center = (
    <section class="mx-auto w-full max-w-3xl px-4 py-6" aria-label={format(t`Calls`)}>
      <Switch>
        <Match when={vm.state() === 'loading'}>
          <p class="text-sm text-secondary" role="status" data-testid="calls-loading">
            {format(t`Loading calls…`)}
          </p>
        </Match>
        <Match when={vm.state() === 'error'}>
          <div class="space-y-2" data-testid="calls-error">
            <p class="text-sm text-primary">{format(t`The calls could not be loaded.`)}</p>
            <button
              type="button"
              class="inline-flex min-h-9 items-center rounded-md border border-border-interactive px-3 text-sm font-medium text-primary focus-ring"
              onClick={() => vm.retry()}
            >
              {format(t`Try again`)}
            </button>
          </div>
        </Match>
        <Match when={vm.state() === 'ready'}>
          <Show when={vm.markError()}>
            {error => (
              <p class="mb-3 text-sm text-primary" role="alert" data-testid="calls-mark-error">
                {error()}
              </p>
            )}
          </Show>
          <CallHistory
            history={vm.history()}
            marking={vm.marking()}
            onMark={(id, mark) => void vm.mark(id, mark)}
          />
        </Match>
      </Switch>
    </section>
  );
  return (
    <BrowsePageFrame
      shell={vm}
      title={format(t`Calls`)}
      testId="calls"
      rightToggleLabel={format(t`Toggle the right sidebar`)}
      center={center}
      contents={<></>}
    />
  );
}
