/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hub's password sign-in page (`/auth/password`, WSIGN-AREQ2): the shared
 * `PasswordSignInView` over its page ViewModel.
 */

import type { JSX } from 'solid-js';
import { PasswordSignInView } from '@agent-harbor/webui-shared/components/sign-in/index';

import type { PasswordSignInPageVM } from './password-sign-in-page-vm';

export function PasswordSignInPageView(props: { vm: PasswordSignInPageVM }): JSX.Element {
  const vm = () => props.vm;
  return (
    <PasswordSignInView
      password={vm().password()}
      onPasswordInput={value => vm().setPassword(value)}
      keepSignedIn={vm().keepSignedIn()}
      onKeepSignedInChange={value => vm().setKeepSignedIn(value)}
      busy={vm().busy()}
      passkeyPending={vm().passkeyPending()}
      waitSeconds={vm().waitSeconds()}
      message={vm().message()}
      notSet={vm().notSet()}
      insecureOrigin={vm().insecureOrigin()}
      passwordOffered={vm().passwordOffered()}
      passkeyHref="/auth/passkey"
      passkeyAlternative={vm().passkeyAlternative()}
      onSubmit={() => void vm().submit()}
    />
  );
}
