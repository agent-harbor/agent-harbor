/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The email-verification page: the shared sign-in view of the outcome, on a
 * deployment with hosted auth (`PlatformOnly`; elsewhere the upgrade note).
 */

import { onMount, type JSX } from 'solid-js';
import { VerifyEmailView } from '@agent-harbor/webui-shared/components/sign-in/index';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import { PlatformOnly } from '../../components/platform/PlatformOnly';
import type { VerifyEmailPageVM } from './verify-email-page-vm';

function Content(props: { vm: VerifyEmailPageVM }): JSX.Element {
  onMount(() => void props.vm.start());
  return <VerifyEmailView state={props.vm.state()} message={props.vm.message()} />;
}

export function VerifyEmailPageView(props: { vm: VerifyEmailPageVM }): JSX.Element {
  return (
    <PlatformOnly feature="auth" featureLabel={format(t`Authentication`)}>
      <Content vm={props.vm} />
    </PlatformOnly>
  );
}
