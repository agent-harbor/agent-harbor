/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sign-in (`/auth/login`) page stories (WTA-AREQ5): the production
 * AuthFormPageView over createAuthFormPageVM and the stand-in account calls
 * (`stand-ins/auth.ts`). On a hosted deployment the page is the platform's
 * sign-in form (in a checkout without the platform submodule, the contract's
 * notice); in local mode it is the upgrade card.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { PlatformCapabilities } from '../../contexts/PlatformContext';
import { AuthFormPageView } from '../../pages/auth/AuthFormPageView';
import { createAuthFormPageVM } from '../../pages/auth/auth-form-page-vm';
import { HOSTED_CAPABILITIES, LOCAL_CAPABILITIES, standInServices } from '../../stand-ins';
import { createStandInAuthPageServices } from '../../stand-ins/auth';
import { AuthPageFrame } from './auth-page';

function page(capabilities: PlatformCapabilities) {
  const vm = createAuthFormPageVM(standInServices(createStandInAuthPageServices()), {
    kind: 'login',
    navigate: () => undefined,
    getParam: () => undefined,
  });
  return (
    <AuthPageFrame capabilities={capabilities}>
      <AuthFormPageView vm={vm} />
    </AuthPageFrame>
  );
}

const meta = {
  title: 'Pages/Auth/Login',
  component: AuthFormPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof AuthFormPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** A hosted deployment: the sign-in form. */
export const Hosted: Story = { render: () => page(HOSTED_CAPABILITIES) };

/** Local mode: sign-in is a platform feature, so the page is the upgrade card. */
export const Local: Story = { render: () => page(LOCAL_CAPABILITIES) };
