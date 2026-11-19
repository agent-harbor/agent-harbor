/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/traffic/{id}` page: the document title and the traffic panel over the
 * page's view model.
 */

import { Title } from '@solidjs/meta';

import { LlmTrafficPanel } from '../../components/llm-traffic/LlmTrafficPanel';
import type { LlmTrafficPageVM } from '../../viewmodel/llm-traffic-page-vm';

export function LlmTrafficPageView(props: { vm: LlmTrafficPageVM }) {
  return (
    <>
      <Title>LLM Traffic</Title>
      <LlmTrafficPanel vm={props.vm} />
    </>
  );
}
