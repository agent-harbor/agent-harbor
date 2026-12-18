/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/settings`: the Settings page, `SettingsPageView` over
 * `createSettingsPageVM`; this route supplies the page's services (the live
 * API and the browser's voice capture, unless a provider supplies others).
 */

import { Title, Meta } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { SettingsPageView } from '../../pages/settings/SettingsPageView';
import { useSettingsServices } from '../../pages/settings/services-context';
import { createSettingsPageVM, type TabId } from '../../pages/settings/settings-page-vm';

export default function Settings(props: { initialTab?: TabId }) {
  const vm = createSettingsPageVM(
    useSettingsServices(),
    props.initialTab ? { initialTab: props.initialTab } : {},
  );
  return (
    <>
      <Title>{format(t`Agent Harbor — Settings`)}</Title>
      <Meta
        name="description"
        content={format(
          t`Configure Agent Harbor settings including theme, keyboard shortcuts, agents, and IDE integration`,
        )}
      />
      <SettingsPageView vm={vm} />
    </>
  );
}
