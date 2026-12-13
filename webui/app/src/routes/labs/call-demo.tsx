/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * /labs/call-demo: the staged agent-call demo (VUC-D1). Outside the app shell,
 * so it needs no hub API; present only in development builds and in a build
 * made with VITE_AH_LABS=1 (labsEnabled). The client is made in the browser
 * only (onMount), never during server rendering.
 */

import { Title } from '@solidjs/meta';
import { Show, createSignal, onCleanup, onMount } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { createCallDemoClient } from '~/lib/voice/call-demo-client';
import { CallDemoPageView, CallDemoUnavailablePageView } from '~/pages/call-demo/CallDemoPageView';
import {
  callDemoServerUrl,
  createCallDemoPageVM,
  labsEnabled,
  type CallDemoPageVM,
} from '~/pages/call-demo/call-demo-page-vm';

export default function CallDemoRoute() {
  const enabled = labsEnabled(import.meta.env as { DEV?: boolean; VITE_AH_LABS?: string });
  const [vm, setVm] = createSignal<CallDemoPageVM | null>(null);
  onMount(() => {
    if (!enabled) return;
    const model = createCallDemoPageVM(onEvent =>
      createCallDemoClient({ url: callDemoServerUrl(window.location), onEvent }),
    );
    setVm(model);
    onCleanup(() => model.dispose());
  });
  return (
    <>
      <Title>
        {format(
          t({
            comment: 'The browser tab title of the experimental call demo page.',
          })`Agent Harbor — Labs: agent call demo`,
        )}
      </Title>
      <Show when={enabled} fallback={<CallDemoUnavailablePageView />}>
        <Show when={vm()}>{model => <CallDemoPageView {...model()} />}</Show>
      </Show>
    </>
  );
}
