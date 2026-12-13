/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Arena Chat/Research Page
 *
 * Send the same question to two anonymized LLM models and compare their
 * responses side-by-side. After both models respond, vote for a winner
 * to update ELO ratings. Models are revealed only after voting.
 */

import { Title, Meta } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { ArenaPageView } from '../../pages/arena/ArenaPageView';
import { createArenaPageVM } from '../../pages/arena/arena-page-vm';
import { useArenaServices } from '../../pages/arena/services-context';

export default function ArenaPage() {
  const vm = createArenaPageVM(useArenaServices());
  return (
    <>
      <Title>{format(t`Agent Harbor — Arena`)}</Title>
      <Meta
        name="description"
        content={format(t`Compare LLM responses head-to-head in blind arena battles`)}
      />
      <ArenaPageView {...vm} />
    </>
  );
}
