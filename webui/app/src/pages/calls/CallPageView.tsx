/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls/{id}` (specs/WebUI-PRD.md WCALL-AREQ7): the ring full size while it
 * rings, the call panel once this tab answered (the large-screen call with
 * `?display=large`, WCALL-AREQ9), the call's state with no audio while another
 * device holds it, and its record afterwards. It reads only its ViewModel
 * (WTA-AREQ6).
 */

import { A } from '@solidjs/router';
import { Title } from '@solidjs/meta';
import { Match, Switch, type JSX } from 'solid-js';

import { CallPanel } from '../../components/calls/CallPanel';
import { CallRecord } from '../../components/calls/CallRecord';
import { IncomingCall } from '../../components/calls/IncomingCall';
import { LATER_CHOICES, reasonText } from '../../components/calls/RingToast';
import { LargeScreenCall } from '../../components/calls/large-screen/LargeScreenCall';
import type { CallPageVM } from './call-page-vm';

const button =
  'inline-flex min-h-9 items-center rounded-md border border-border-interactive px-3 text-sm font-medium text-primary focus-ring';

export function CallPageView(props: { vm: CallPageVM }): JSX.Element {
  const vm = props.vm;
  return (
    <div
      class="h-full overflow-auto bg-surface-page"
      data-testid="call-page"
      data-state={vm.state()}
    >
      <Title>{`${vm.title()} — Agent Harbor`}</Title>
      <Switch>
        <Match when={vm.state() === 'loading'}>
          <p class="p-6 text-sm text-secondary" role="status">
            Loading the call…
          </p>
        </Match>
        <Match when={vm.state() === 'error'}>
          <div class="space-y-2 p-6" data-testid="call-page-error">
            <p class="text-sm text-primary">The call could not be loaded.</p>
            <button type="button" class={button} onClick={() => vm.retry()}>
              Try again
            </button>
          </div>
        </Match>
        <Match when={vm.state() === 'missing'}>
          <div class="space-y-2 p-6" data-testid="call-page-missing">
            <p class="text-sm text-primary">There is no such call.</p>
            <A href="/calls" class="text-sm text-primary underline focus-ring">
              All calls
            </A>
          </div>
        </Match>
        <Match when={vm.state() === 'ringing' && vm.ringing()}>
          {shown => (
            <div class="mx-auto w-full max-w-xl p-6" data-testid="call-page-ringing">
              <IncomingCall
                kind={shown().ring.kind === 'urgent_call' ? 'urgent' : 'call_request'}
                ring={{
                  call_id: shown().ring.ringId,
                  title: shown().ring.title,
                  situation: shown().ring.situation,
                  why_now: shown().ring.whyNow,
                  talker: '',
                }}
                whoAsks={shown().ring.whoAsks}
                reason={shown().ring.reason ? reasonText(shown().ring.reason!) : undefined}
                firstQuestion={shown().ring.firstQuestion}
                notice={shown().notice}
                busy={shown().busy}
                answerDisabledReason={
                  vm.secureContext() ? undefined : 'Calls need HTTPS on this address.'
                }
                laterChoices={LATER_CHOICES}
                onLaterChoice={choice => vm.later(choice)}
                answer={() => vm.answer()}
                decline={() => vm.decline()}
                later={() => vm.later('15m')}
                textMe={() => vm.textMe()}
              />
            </div>
          )}
        </Match>
        <Match when={vm.state() === 'here' && vm.here()}>
          {call => (
            <Switch>
              <Match when={vm.large()}>
                {/* The call alone, over the shell (WCALL-AREQ9). */}
                <div
                  class="fixed inset-0 z-[60] overflow-auto bg-surface-page"
                  data-testid="call-page-large"
                >
                  <LargeScreenCall vm={call()} microphone="live" />
                </div>
              </Match>
              <Match when={!vm.large()}>
                <div class="mx-auto h-full w-full max-w-xl" data-testid="call-page-here">
                  <CallPanel vm={call()} />
                </div>
              </Match>
            </Switch>
          )}
        </Match>
        <Match when={vm.state() === 'elsewhere' && vm.record()}>
          {record => (
            <div class="space-y-4 p-6" data-testid="call-page-elsewhere">
              <p class="text-sm font-semibold text-primary" role="status">
                In progress{record().answeredOn ? ` on ${record().answeredOn}` : ''}. This device
                has no audio for it.
              </p>
              <CallRecord record={record()} />
            </div>
          )}
        </Match>
        <Match when={vm.state() === 'ended' && vm.record()}>
          {record => (
            <div class="p-6" data-testid="call-page-ended">
              <CallRecord
                record={record()}
                onAnswerVerdict={vm.answerVerdict}
                verdictBusy={vm.verdictBusy()}
                verdictError={vm.verdictError()}
              />
            </div>
          )}
        </Match>
      </Switch>
    </div>
  );
}
