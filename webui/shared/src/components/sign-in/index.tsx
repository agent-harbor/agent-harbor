/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's sign-in Views (`specs/WebUI-PRD.md`, WSIGN-AREQ2), shared so the
 * hosted platform's `LoginPage` can adopt `SignInShell` and its parts.
 */

export { AgentHarborMark, type AgentHarborMarkProps } from './AgentHarborMark.js';
export { SignInShell, type SignInShellProps } from './SignInShell.js';
export {
  InlineCodeText,
  INLINE_CODE_CLASS,
  KeepSignedInCheckbox,
  SET_PASSWORD_OVER_SERVER,
  PasswordField,
  SetPasswordCommand,
  SIGN_IN_INPUT_CLASS,
  SIGN_IN_LINK_CLASS,
  SignInButton,
  SignInMessage,
  type KeepSignedInCheckboxProps,
  type PasswordFieldProps,
  type SetPasswordCommandProps,
  type SignInButtonProps,
  type SignInMessageProps,
  type SignInNotice,
  type SignInTone,
} from './SignInParts.js';
export {
  INSECURE_ORIGIN_WARNING,
  PasswordSignInView,
  SIGN_IN_CONTEXT,
  type PasswordSignInViewProps,
} from './PasswordSignInView.js';
export {
  DeviceVerificationView,
  type DeviceVerificationViewProps,
  type DeviceVerificationViewState,
} from './DeviceVerificationView.js';
export {
  InviteAcceptView,
  type InviteAcceptViewProps,
  type InviteAcceptViewState,
  type InviteDetails,
  type InviteLinkState,
} from './InviteAcceptView.js';
export {
  VerifyEmailView,
  type VerifyEmailViewProps,
  type VerifyEmailViewState,
} from './VerifyEmailView.js';
export {
  PASSKEY_INSECURE_WARNING,
  PasskeySignInView,
  type PasskeySignInViewProps,
} from './PasskeySignInView.js';
