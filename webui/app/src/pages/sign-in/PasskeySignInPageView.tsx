/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hub's passkey sign-in page (`/auth/passkey`, WSIGN-AREQ2): the shared
 * `PasskeySignInView` over its page ViewModel.
 */

import type { JSX } from 'solid-js';
import { PasskeySignInView } from '@agent-harbor/webui-shared/components/sign-in/index';

import type { PasskeySignInPageVM } from './passkey-sign-in-page-vm';

export function PasskeySignInPageView(props: { vm: PasskeySignInPageVM }): JSX.Element {
  const vm = () => props.vm;
  return (
    <PasskeySignInView
      secure={vm().secure()}
      methodsKnown={vm().methods() !== null}
      passkeyOffered={vm().methods()?.passkey === true}
      enrolOffered={vm().methods()?.enrol === true}
      bothFactors={vm().methods()?.mode === 'password+passkey'}
      passwordOffered={vm().methods()?.password === true}
      keepSignedIn={vm().keepSignedIn()}
      onKeepSignedInChange={value => vm().setKeepSignedIn(value)}
      busy={vm().busy()}
      waitSeconds={vm().waitSeconds()}
      message={vm().message()}
      nickname={vm().nickname()}
      onNicknameInput={value => vm().setNickname(value)}
      onSignIn={() => void vm().signIn()}
      onEnrol={() => void vm().enrol()}
      passwordHref="/auth/password"
    />
  );
}
