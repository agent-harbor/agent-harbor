/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Welcome page (thin route shell): the theme step of first-run onboarding
 * (specs/Design-System/Themes.md THM-9). The hosted organization wizard
 * finishes here (`ONBOARDING_SUCCESS_PATH`); `?next=` names where it goes
 * after (a path of this app, `/` otherwise). The page is
 * pages/welcome/WelcomePageView over createWelcomePageVM.
 */

import { Title } from '@solidjs/meta';
import { useNavigate, useSearchParams } from '@solidjs/router';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { resyncAccountTheme, useTheme } from '~/contexts/ThemeContext';
import { WelcomePageView } from '~/pages/welcome/WelcomePageView';
import { createWelcomePageVM } from '~/pages/welcome/welcome-page-vm';

export default function WelcomeRoute() {
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const next = searchParams['next'];
  const vm = createWelcomePageVM({
    readAccount: resyncAccountTheme,
    commit: useTheme().commit,
    navigate: (path, options) => navigate(path, options),
    next: typeof next === 'string' ? next : undefined,
  });
  return (
    <>
      <Title>
        {format(
          t({
            comment: 'The browser tab title of the theme step of onboarding.',
          })`Choose a theme - Agent Harbor`,
        )}
      </Title>
      <WelcomePageView vm={vm} />
    </>
  );
}
