/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/traffic/{id}` page: the document title and the traffic panel over the
 * page's view model.
 */

import { Title } from '@solidjs/meta';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { LlmTrafficPanel } from '../../components/llm-traffic/LlmTrafficPanel';
import type { LlmTrafficPageVM } from '../../viewmodel/llm-traffic-page-vm';

export function LlmTrafficPageView(props: {
  vm: LlmTrafficPageVM;
  /** The task page's feed at an exchange's moment. */
  onGui?: (atMs: number) => void;
}) {
  return (
    <>
      <Title>{format(t`LLM Traffic`)}</Title>
      <LlmTrafficPanel vm={props.vm} onGui={props.onGui} />
    </>
  );
}
